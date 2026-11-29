// Tenants: who asks and who answers.

import { h, mount, icon } from "../lib/dom.js";
import { get, post, patch } from "../lib/api.js";
import { pageHead, table, mark, toast, formDialog, field, act } from "../lib/widgets.js";
import { ago, when } from "../lib/format.js";
import { priorityMark, money, slot, PRIORITISATIONS, PRIORITISATION_LABEL } from "../lib/terms.js";
import { formsFromSpec } from "./forms.js";

async function register(capabilities) {
  const name = h("input", { type: "text", required: true });
  const contact = h("input", { type: "text" });
  const prioritisation = h("select", PRIORITISATIONS.map(([value, label]) => h("option", { value }, label)));
  const members = h("input", { type: "text", placeholder: "lena, omar" });
  const boxes = capabilities.filter((c) => c.is_active).map((c) => [c, h("input", { type: "checkbox" })]);
  const human = h("input", { type: "checkbox" });
  const instructions = h("textarea", { rows: 3, placeholder: "What to do, where things are, whom to ask." });
  const advanced = h("textarea.code", { rows: 6, placeholder: '[{"quantity": "density", "method": "vibrating_tube_densimetry", "limitations": [{"temperature": [{"min": 288.15, "max": 318.15}]}]}]' });
  return formDialog({
    title: "Register tenant", large: true, submitLabel: "Register",
    body: h("div.stack-s",
      field("Name", name), field("Contact person", contact),
      field("Members", members, { hint: "Comma-separated user names. Empty: any signed-in user." }),
      field("Prioritisation", prioritisation, { hint: "How it picks its next request. Shown to requesters." }),
      h("fieldset", h("legend", "Capabilities"), h("p.hint.muted.small", "Leave empty for a tenant that only requests."),
        h("div.columns", boxes.map(([c, box]) => h("label.choice", box, `${c.quantity} / ${c.method}`)))),
      h("fieldset", h("legend", "Answering"),
        h("label.choice", human, h("span", "Answered by people ", h("span.muted.small", "(human tenant). Requests appear in the members' task lists."))),
        field("Instructions", instructions, { hint: "Optional. Shown with every request. Forms and processes per capability are set under “Answering”." })),
      h("details", h("summary.small", "Limitations as JSON"), field("Limitations", advanced, { hint: "Overrides the selection above. A list of {quantity, method, limitations}." }))),
    submit: async () => {
      let limitations = boxes.filter(([, box]) => box.checked).map(([c]) => ({ quantity: c.quantity, method: c.method, limitations: [] }));
      if (advanced.value.trim()) {
        try {
          limitations = JSON.parse(advanced.value);
        } catch {
          throw new Error("Invalid JSON.");
        }
      }
      return post("/api/v1/tenants", {
        name: name.value.trim(), contact_person: contact.value.trim(), limitations, members: members.value.split(",").map((m) => m.trim()).filter(Boolean),
        prioritisation: prioritisation.value,
        ...(human.checked ? { kind: "human", instructions: instructions.value.trim() ? { "*": instructions.value.trim() } : {} } : {}),
      });
    },
  });
}

async function editMembers(tenant) {
  const members = h("input", { type: "text", value: tenant.members.join(", ") });
  return formDialog({
    title: `Members of ${tenant.name}`, submitLabel: "Save",
    body: field("Members", members, { hint: "Comma-separated user names. Empty: any signed-in user." }),
    submit: async () => patch(`/api/v1/tenants/${encodeURIComponent(tenant.uuid)}`, { members: members.value.split(",").map((m) => m.trim()).filter(Boolean) }),
  });
}

/** How a human tenant serves each of its capabilities: what its people
    are told, the form they answer with, or the process that does it. */
async function editAnswering(tenant) {
  const [forms, processes] = await Promise.all([get("/api/v1/forms"), get("/api/v1/processes")]);
  const human = h("input", { type: "checkbox", checked: tenant.kind === "human" });
  const rows = tenant.limitations.map((l) => {
    const key = `${l.quantity}/${l.method}`;
    const fits = processes.filter((p) => p.definition && p.definition.provides && p.definition.provides.quantity === l.quantity && p.definition.provides.method === l.method);
    const instructions = h("textarea", { rows: 2, value: (tenant.instructions || {})[key] || "", placeholder: (tenant.instructions || {})["*"] || "What to do, where things are, whom to ask." });
    const form = h("select", h("option", { value: "" }, "Generated from the result schema"),
      forms.map((f) => h("option", { value: f.id, selected: (tenant.forms || {})[key] === f.id }, f.name || f.id)));
    const workflow = h("select", h("option", { value: "" }, "None (answer with the form)"),
      fits.map((p) => h("option", { value: p.process_id, selected: (tenant.workflows || {})[key] === p.process_id }, p.name || p.process_id)));
    const formField = field("Result form", form);
    const sync = () => { formField.hidden = Boolean(workflow.value); };
    workflow.addEventListener("change", sync);
    sync();
    return { key, instructions, form, workflow, node: h("fieldset", h("legend", `${l.quantity} / ${l.method}`),
      field("Instructions", instructions),
      field("Process", workflow, { hint: fits.length ? "A request starts this process; its tasks go to the members." : "No deployed process has a “Capability requested” start event for this capability." }),
      formField) };
  });
  const prioritisation = h("select", PRIORITISATIONS.map(([value, label]) => h("option", { value, selected: value === (tenant.prioritisation || "priority") }, label)));
  const body = h("div.stack-s",
    field("Prioritisation", prioritisation, { hint: "How it picks its next request. Shown to requesters." }),
    h("label.choice", human, h("span", "Answered by people ", h("span.muted.small", "(human tenant). Otherwise by a program."))),
    rows.length ? rows.map((r) => r.node) : h("p.muted", "This tenant offers no capabilities."));
  const sync = () => { for (const row of rows) row.node.disabled = !human.checked; };
  human.addEventListener("change", sync);
  sync();
  return formDialog({
    title: `Answering: ${tenant.name}`, large: true, submitLabel: "Save",
    body,
    submit: async () => {
      const pick = (control) => Object.fromEntries(rows.map((r) => [r.key, r[control].value.trim()]).filter(([, value]) => value));
      const instructions = pick("instructions");
      if ((tenant.instructions || {})["*"]) instructions["*"] = tenant.instructions["*"];
      return patch(`/api/v1/tenants/${encodeURIComponent(tenant.uuid)}`, { kind: human.checked ? "human" : "external", prioritisation: prioritisation.value, instructions, forms: pick("form"), workflows: pick("workflow") });
    },
  });
}

/** The rule a tenant advertises, unless it is the usual one. */
const rule = (t) => (t.limitations.length && t.prioritisation && t.prioritisation !== "priority" ? `takes requests: ${PRIORITISATION_LABEL[t.prioritisation].toLowerCase()}` : null);

function answers(t) {
  if (t.kind === "engine") return "built in, answers for deployed processes";
  if (t.kind !== "human") return [t.contact_person, rule(t)].filter(Boolean).join("; ");
  const own = Object.keys(t.workflows || {}).length;
  const forms = Object.keys(t.forms || {}).length;
  return ["answered by people", own ? `${own === 1 ? "one capability" : `${own} capabilities`} by process` : null, forms ? `${forms === 1 ? "one" : forms} with a custom form` : null, rule(t)].filter(Boolean).join("; ");
}

/** The sheet of a tenant: what it has taken on, when it is booked and
    when its results are expected. */
export async function tenantSheet(ctx, uuid) {
  const host = h("div");
  const load = async () => {
    const [sheet, spec] = await Promise.all([get(`/api/v1/tenants/${encodeURIComponent(uuid)}/sheet`), get(`/api/v1/tenants/${encodeURIComponent(uuid)}/forms`)]);
    ctx.title(`${sheet.tenant.name}`);
    const open = sheet.rows.filter((row) => row.state !== "done");
    const done = sheet.rows.filter((row) => row.state === "done");
    const asked = (row) => (row.origin ? h("a", { href: `#/instances/${row.origin.instance}` }, `Process ${row.origin.process_id}`) : row.asked_by || "");
    const booked = (row, none) => (row.schedule && (row.schedule.booked_from || row.schedule.booked_until)
      ? [slot(row.schedule.booked_from, row.schedule.booked_until), row.schedule.resource ? h("span.sub", row.schedule.resource) : null]
      : h("span.muted", none));
    const columns = (finished) => [
      finished ? { label: "Answered", cell: (row) => h("span.when", { title: row.resolved_at }, when(row.resolved_at)) }
        : { label: "Booked", cell: (row) => booked(row, row.state === "offered" ? "offer made" : "not booked") },
      { label: "Request", cell: (row) => [h("a", { href: `#/requests/${row.request}` }, `${row.quantity} / ${row.methods.join(", ")}`), " ", priorityMark(row.priority),
        row.instance ? h("span.sub", h("a", { href: `#/instances/${row.instance}` }, "process instance")) : null] },
      { label: "Requested by", cell: asked },
      ...(finished ? [{ label: "Booked", cell: (row) => booked(row, "") }] : []),
      ...(finished ? [] : [{ label: "Result expected", cell: (row) => (row.schedule && row.schedule.expected_at ? [when(row.schedule.expected_at), row.needed_by ? h("span.sub", `needed by ${when(row.needed_by)}`) : null]
        : row.offer && row.offer.expected_at ? [when(row.offer.expected_at), h("span.sub", "as offered")] : row.needed_by ? h("span.muted", `needed by ${when(row.needed_by)}`) : h("span.muted", "not specified")) }]),
      { label: "Price", class: "num", cell: (row) => (row.awarded ? money(row.awarded.price, row.awarded.currency, "no charge") : row.offer ? [money(row.offer.price, row.offer.currency, "no charge"), h("span.sub", "offered")] : h("span.muted", "")) },
      ...(finished ? [] : [{ label: "Posted", cell: (row) => h("span.when", { title: row.ctime }, ago(row.ctime)) }]),
    ];
    mount(host,
      pageHead(`${sheet.tenant.name}`, "Requests, bookings and forms of this tenant.", [], [h("a", { href: "#/tenants" }, "Tenants")]),
      h("p.muted.small", "Tenant ID: ", h("span.id", sheet.tenant.uuid), ". Takes requests: ", (PRIORITISATION_LABEL[sheet.tenant.prioritisation] || "By priority").toLowerCase(), "."),
      h("section", h("div.sectionhead", h("h2", "Open"), h("span.muted.small", `${open.length}`)),
        table(columns(false), open, { emptyText: "No open requests.", onRow: (row) => ctx.go(`#/requests/${row.request}`) })),
      h("section", h("div.sectionhead", h("h2", "Done"), h("span.muted.small", `${done.length}`)),
        table(columns(true), done, { emptyText: "No results yet.", onRow: (row) => ctx.go(`#/requests/${row.request}`) })),
      specForms(ctx, uuid, spec));
  };
  await load();
  ctx.onChanges((topics) => {
    if (!topics || ["requests", "results", "offers", "forms", "tenants"].some((t) => topics.includes(t))) load().catch(() => {});
  });
  return host;
}

/** The forms that follow from what a tenant offers: one to ask for each
    capability, one for its result. */
function specForms(ctx, uuid, spec) {
  const capabilities = [];
  for (const form of spec.forms) {
    let row = capabilities.find((c) => c.quantity === form.quantity && c.method === form.method);
    if (!row) capabilities.push(row = { quantity: form.quantity, method: form.method });
    row[form.purpose] = form;
  }
  const cell = (form) => {
    if (!form) return null;
    const make = h("button.quiet", { type: "button", onclick: async () => {
      const saved = await formsFromSpec({ preset: { tenant: uuid, quantity: form.quantity, method: form.method, purpose: form.purpose } });
      if (saved) ctx.go(`#/forms/${encodeURIComponent(saved.id)}`);
    } }, form.saved ? "Regenerate" : "Generate");
    return h("div.actions", h("span.muted.small", `${form.fields} ${form.fields === 1 ? "field" : "fields"}`),
      form.saved ? h("a", { href: `#/forms/${encodeURIComponent(form.id)}` }, "Open form") : null, make);
  };
  return h("section", h("div.sectionhead", h("h2", "Forms"), h("span.muted.small", `${spec.forms.length}`)),
    h("p.muted.small", "Generated from the tenant's capabilities and limitations."),
    table([
      { label: "Capability", cell: (row) => h("a", { href: `#/capabilities/${encodeURIComponent(row.quantity)}/${encodeURIComponent(row.method)}` }, `${row.quantity} / ${row.method}`) },
      { label: "Request form", cell: (row) => cell(row.request) },
      { label: "Result form", cell: (row) => cell(row.result) },
    ], capabilities, { emptyText: spec.unknown.length ? `No capability registered for ${spec.unknown.join(", ")}.` : "This tenant offers no capabilities." }));
}

export async function tenantList(ctx) {
  ctx.title("Tenants");
  const host = h("div");
  const load = async () => {
    const [rows, capabilities] = await Promise.all([get("/api/v1/tenants"), get("/api/v1/capabilities")]);
    const admin = ctx.user.is_admin;
    mount(host,
      pageHead("Tenants", "Instruments, simulations and labs that request or offer quantities.",
        admin ? [h("button", { type: "button", onclick: async () => { if (await register(capabilities)) toast("Tenant registered."); } }, icon("plus"), "Register tenant")] : []),
      table([
        { label: "Tenant", cell: (t) => [h("a", { href: `#/tenants/${t.uuid}` }, h("strong", t.name)), h("span.sub", answers(t))] },
        { label: "State", cell: (t) => (t.is_active ? mark("resolved", "active") : mark("retracted", "inactive")) },
        { label: "Capabilities", cell: (t) => (t.limitations.length ? h("ul", t.limitations.map((l) => h("li", h("a", { href: `#/capabilities/${encodeURIComponent(l.quantity)}/${encodeURIComponent(l.method)}` }, `${l.quantity} / ${l.method}`)))) : h("span.muted", "requests only")) },
        { label: "Members", cell: (t) => (t.kind === "engine" ? h("span.muted", "the server") : t.members.length ? t.members.join(", ") : h("span.muted", "any signed-in user")) },
        ...(admin ? [{ label: "", cell: (t) => (t.kind === "engine" ? null : h("div.actions",
          h("button.quiet", { type: "button", onclick: async () => { if (await editMembers(t)) toast("Members saved."); } }, "Members"),
          h("button.quiet", { type: "button", onclick: async () => { if (await editAnswering(t)) toast("Saved."); } }, "Answering"),
          h("button.quiet", { type: "button", onclick: (e) => act(e.target, () => patch(`/api/v1/tenants/${encodeURIComponent(t.uuid)}`, { is_active: !t.is_active })) }, t.is_active ? "Deactivate" : "Activate"))) }] : []),
      ], rows, { emptyText: "No tenants registered." }));
  };
  await load();
  ctx.onChanges((topics) => {
    if (!topics || topics.includes("tenants")) load().catch(() => {});
  });
  return host;
}
