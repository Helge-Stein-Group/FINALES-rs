// FINALES requests and results: listing, posting, answering.

import { h, mount, icon } from "../lib/dom.js";
import { get, post, api } from "../lib/api.js";
import { pageHead, table, tabs, mark, tree, toast, act, formDialog, field, confirmDialog, failure, exportForNomad } from "../lib/widgets.js";
import { journal, releaseFiles } from "../lib/journal.js";
import { ago, when, shortId } from "../lib/format.js";
import { schemaForm } from "../forms/schemaform.js";
import { PRIORITIES, QOS, qosMark, priorityMark, scheduleLine, termFacts, scheduleFacts, offersTable, offerForm, scheduleForm, fromLocalInput } from "../lib/terms.js";

/** What goes under the status of a request in a list. */
function statusNote(r) {
  if (r.status === "pending" && r.allocation === "offers") return h("span.sub", r.open_offers ? `${r.open_offers} ${r.open_offers === 1 ? "offer" : "offers"} so far` : "waiting for offers");
  if (r.status === "pending" && !r.served) return h("span.sub", "no provider");
  if (r.status === "reserved") {
    const who = r.served_by_name || (r.last_change && r.last_change.by) || (r.handler ? "a process" : "");
    return h("span.sub", [who && `with ${who}`, scheduleLine(r.schedule)].filter(Boolean).join("; "));
  }
  return null;
}

const STATUSES = ["pending", "reserved", "resolved", "retracted", "unsolicited"];

function origin(r) {
  if (r.origin) return h("a", { href: `#/instances/${r.origin.instance}` }, `Process ${r.origin.process_id}`);
  return r.tenant_name || shortId(r.tenant_uuid);
}

export async function requestList(ctx) {
  ctx.title("Requests");
  let status = ctx.query.status || "";
  const host = h("div");
  const load = async () => {
    const data = await get("/api/v1/requests", { status, limit: 200 });
    const total = Object.values(data.by_status).reduce((a, b) => a + b, 0);
    mount(host,
      pageHead("Requests", "Requests for quantities and their results.", [
        h("a.button.primary", { href: "#/requests/new" }, icon("plus"), "New request"),
      ]),
      tabs([{ id: "", label: "All", count: total }, ...STATUSES.map((s) => ({ id: s, label: s.replace(/^./, (c) => c.toUpperCase()), count: data.by_status[s] }))], status, (id) => { status = id; load(); }),
      table([
        { label: "Request", cell: (r) => [h("a", { href: `#/requests/${r.uuid}` }, r.quantity), " ", priorityMark(r.priority), " ", qosMark(r.qos), h("span.sub", r.methods.join(", "))] },
        { label: "Status", cell: (r) => [mark(r.status), statusNote(r)] },
        { label: "Requested by", cell: origin },
        { label: "Results", class: "num", cell: (r) => (r.results ? String(r.results) : h("span.muted", "0")) },
        { label: "Posted", cell: (r) => h("span.when", { title: r.ctime }, ago(r.ctime)) },
      ], data.items, { emptyText: status ? `No ${status} requests.` : "No requests yet.", onRow: (r) => ctx.go(`#/requests/${r.uuid}`) }),
      data.total > data.items.length ? h("p.muted.small", `Showing ${data.items.length} of ${data.total}.`) : null);
  };
  await load();
  ctx.onChanges((topics) => {
    if (!topics || topics.includes("requests") || topics.includes("results")) load().catch(() => {});
  });
  return host;
}

/** A schema-driven editor with a JSON view of the same value. */
export function valueEditor(schema, initial) {
  const form = schemaForm(schema, initial);
  const area = h("textarea.code", { rows: 14, hidden: true, "aria-label": "JSON" });
  let asJson = false;
  const toggle = h("button.quiet", { type: "button" }, "Edit as JSON");
  toggle.addEventListener("click", () => {
    if (!asJson) {
      area.value = JSON.stringify(form.value(), null, 2);
    } else {
      try {
        form.set(JSON.parse(area.value));
      } catch {
        toast("Invalid JSON. Fix it before switching back.", true);
        return;
      }
    }
    asJson = !asJson;
    area.hidden = !asJson;
    form.node.hidden = asJson;
    toggle.textContent = asJson ? "Edit as form" : "Edit as JSON";
  });
  return { node: h("div.stack-s", form.node, area, h("div", toggle)), value: () => (asJson ? JSON.parse(area.value) : form.value()) };
}

export async function requestNew(ctx) {
  ctx.title("New request");
  const [capabilities, tenants] = await Promise.all([get("/api/v1/capabilities"), get("/api/v1/tenants")]);
  const usable = capabilities.filter((c) => c.is_active);
  const mine = tenants.filter((t) => t.is_active && t.kind !== "engine" && (ctx.user.is_admin || !t.members.length || t.members.includes(ctx.user.username)));
  // Tenants the user belongs to first, then those that only ask.
  const rank = (t) => (t.members.includes(ctx.user.username) ? 0 : 2) + (t.limitations.length ? 1 : 0);
  mine.sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
  let chosen = usable.find((c) => c.quantity === ctx.query.quantity && c.method === ctx.query.method) || null;
  const body = h("div.stack");
  const capability = h("select", h("option", { value: "" }, "Select a capability"),
    usable.map((c, i) => h("option", { value: String(i), selected: c === chosen }, `${c.quantity} / ${c.method}${c.available ? "" : " (not offered)"}`)));
  const tenant = h("select", mine.map((t) => h("option", { value: t.uuid }, t.name)));
  const problem = h("div.notice.bad", { role: "alert", hidden: true });
  let editor = null;

  async function showParameters() {
    if (!chosen) {
      mount(body, h("p.muted", "Select a capability to see its parameters."));
      return;
    }
    const detail = await get(`/api/v1/capabilities/${encodeURIComponent(chosen.quantity)}/${encodeURIComponent(chosen.method)}`);
    editor = valueEditor(detail.json_schema_specifications);
    mount(body,
      h("div.sectionhead", h("h2", "Parameters"), h("a", { href: `#/capabilities/${encodeURIComponent(chosen.quantity)}/${encodeURIComponent(chosen.method)}` }, "Field reference")),
      detail.available ? null : h("p.notice.warn", "No active tenant offers this capability. The request waits until one does."),
      editor.node);
  }
  capability.addEventListener("change", () => {
    chosen = capability.value === "" ? null : usable[Number(capability.value)];
    showParameters().catch((error) => mount(body, failure(error)));
  });
  await showParameters();

  // Priority and price: all optional, and left alone the request is
  // what FINALES2 knows.
  const priority = h("select", PRIORITIES.map(([value, label]) => h("option", { value, selected: value === "normal" }, label)));
  const neededBy = h("input", { type: "datetime-local" });
  const budget = h("input", { type: "number", min: "0", step: "any", placeholder: "none", inputmode: "decimal" });
  const currency = h("input", { type: "text", value: "EUR", maxlength: 12, size: 6 });
  const givenTo = h("select",
    h("option", { value: "" }, "First to reserve"),
    h("option", { value: "cheapest" }, "Cheapest offer"),
    h("option", { value: "earliest" }, "Earliest offer"),
    h("option", { value: "manual" }, "Manual choice"));
  const windowFor = h("select",
    h("option", { value: "" }, "On the first acceptable offer"),
    [["PT1M", "After 1 minute"], ["PT10M", "After 10 minutes"], ["PT1H", "After 1 hour"], ["P1D", "After 1 day"], ["P3D", "After 3 days"]].map(([value, label]) => h("option", { value }, label)));
  const windowField = field("Decision", windowFor, { hint: "Offers are collected until then." });
  windowField.hidden = true;
  givenTo.addEventListener("change", () => { windowField.hidden = givenTo.value !== "cheapest" && givenTo.value !== "earliest"; });
  const qos = h("select", QOS.map(([value, label]) => h("option", { value }, label)));
  const terms = h("details.terms", h("summary", "Priority and price"),
    h("div.stack-s",
      field("Service", qos, { hint: "Low latency: served first, tenants are notified at once. Large files: results carry files instead of bulk data." }),
      h("div.halves.tight", field("Priority", priority, { hint: "Urgent requests are listed first." }), field("Needed by", neededBy)),
      h("div.halves.tight", field("Budget", h("div.inline", budget, currency), { hint: "Offers above it cannot be accepted." }), field("Allocation", givenTo, { hint: "With offers, tenants quote a price and a time." })),
      windowField));
  const termsOf = () => {
    const chosenTerms = {};
    if (priority.value !== "normal") chosenTerms.priority = priority.value;
    if (qos.value !== "standard") chosenTerms.qos = qos.value;
    if (neededBy.value) chosenTerms.needed_by = fromLocalInput(neededBy.value);
    if (budget.value !== "") chosenTerms.budget = { amount: Number(budget.value), currency: currency.value.trim() || "EUR" };
    if (givenTo.value === "manual") chosenTerms.allocation = "offers";
    else if (givenTo.value) {
      chosenTerms.award = givenTo.value;
      if (windowFor.value) chosenTerms.offers_for = windowFor.value;
    }
    return chosenTerms;
  };

  const submit = h("button.primary", { type: "submit" }, "Post request");
  const form = h("form.stack.narrow", { novalidate: true },
    field("Capability", capability),
    mine.length ? field("Requesting tenant", tenant) : h("p.notice.warn", "You are not a member of any tenant. Ask an administrator to add you."),
    body, terms, problem, h("div.actions", submit, h("a.button", { href: "#/requests" }, "Cancel")));
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    problem.hidden = true;
    if (!chosen || !editor || !mine.length) return;
    let parameters;
    try {
      parameters = editor.value();
    } catch {
      problem.textContent = "Invalid JSON.";
      problem.hidden = false;
      return;
    }
    await act(submit, async () => {
      try {
        const id = await post("/requests/", { quantity: chosen.quantity, methods: [chosen.method], parameters: { [chosen.method]: parameters }, tenant_uuid: tenant.value, ...termsOf() });
        ctx.go(`#/requests/${id}`);
      } catch (error) {
        problem.textContent = error.message;
        problem.hidden = false;
      }
    });
  });
  return h("div", pageHead("New request", null, [], [h("a", { href: "#/requests" }, "Requests")]), form);
}

async function postResult(request) {
  const tenant = h("select", request.act_for.map((t) => h("option", { value: t.uuid }, t.name)));
  const method = h("select");
  const slot = h("div");
  let editor = null;
  const load = async () => {
    const offered = request.act_for.find((t) => t.uuid === tenant.value).methods;
    mount(method, offered.map((m) => h("option", { value: m }, m)));
    const detail = await get(`/api/v1/capabilities/${encodeURIComponent(request.quantity)}/${encodeURIComponent(method.value)}`);
    editor = valueEditor(detail.json_schema_result_output);
    mount(slot, editor.node);
  };
  tenant.addEventListener("change", load);
  method.addEventListener("change", load);
  await load();
  return formDialog({
    title: `Post result: ${request.quantity}`, large: true, submitLabel: "Post result",
    body: h("div.stack-s", h("div.halves.tight", field("Tenant", tenant), field("Method", method)), h("div.sectionhead", h("h3", "Result data")), slot),
    submit: async () => post("/results/", {
      data: editor.value(), quantity: request.quantity, method: [method.value],
      parameters: { [method.value]: request.parameters[method.value] }, tenant_uuid: tenant.value, request_uuid: request.uuid,
    }),
  });
}

export async function requestDetail(ctx, id) {
  ctx.title("Request");
  ctx.onLeave(releaseFiles);
  const host = h("div");
  const notes = journal("request", id, { user: ctx.user });
  const setStatus = (status, message) => api("POST", `/requests/${encodeURIComponent(id)}/update_status/`, undefined, { query: { request_id: id, new_status: status, status_change_message: message } });
  const load = async () => {
    const r = await get(`/api/v1/requests/${encodeURIComponent(id)}`);
    const open = r.status === "pending" || r.status === "reserved";
    const byOffers = r.allocation === "offers";
    // Who of the user's tenants could answer: with offers only the one
    // whose offer was accepted.
    const answering = r.act_for.filter((t) => !byOffers || (r.status === "reserved" && r.served_by === t.uuid));
    const serving = r.status === "reserved" ? r.act_for.filter((t) => !r.served_by || r.served_by === t.uuid) : [];
    const myOffer = byOffers ? r.offers.find((o) => o.status === "open" && r.act_for.some((t) => t.uuid === o.tenant_uuid)) : null;
    const actions = [
      open && answering.length ? h("button.primary", { type: "button", onclick: async () => { if (await postResult({ ...r, act_for: answering })) toast("Result posted."); } }, "Post result") : null,
      r.status === "pending" && !byOffers && r.act_for.length ? h("button", { type: "button", onclick: (e) => act(e.target, () => setStatus("reserved", `Reserved by ${ctx.user.username}`)) }, "Reserve") : null,
      r.status === "reserved" || r.status === "retracted" ? h("button", { type: "button", onclick: (e) => act(e.target, () => setStatus("pending", `Reset to pending by ${ctx.user.username}`)) }, "Reset to pending") : null,
      h("button", { type: "button", onclick: (e) => act(e.currentTarget, () => exportForNomad({ request: id })) }, "Export for NOMAD"),
      open ? h("button.danger", { type: "button", onclick: async () => {
        if (await confirmDialog("Retract this request?", r.origin ? "The requesting process step will stop with an incident." : "Tenants will no longer see it.", "Retract")) {
          await setStatus("retracted", `Retracted by ${ctx.user.username}`).catch((error) => toast(error.message, true));
        }
      } }, "Retract") : null,
    ].filter(Boolean);
    mount(host,
      pageHead(`${r.quantity} / ${r.methods.join(", ")}`,
        h("span", mark(r.status), r.status === "pending" && !r.served ? h("span.muted", ", no provider") : null,
          r.priority !== "normal" ? [h("span.muted", ", priority "), priorityMark(r.priority)] : null,
          r.status === "reserved" && scheduleLine(r.schedule) ? h("span.muted", `; ${scheduleLine(r.schedule)}`) : null),
        actions, [h("a", { href: "#/requests" }, "Requests")]),
      h("div.split",
        h("div.stack",
          h("section", h("div.sectionhead", h("h2", "Parameters")),
            r.methods.map((m) => h("div", r.methods.length > 1 ? h("h4", m) : null, tree(r.parameters[m], 3)))),
          byOffers ? h("section", h("div.sectionhead", h("h2", "Offers"),
              h("span.muted.small", r.may_award ? "" : "Only your tenants' offers are shown.")),
            offersTable(r, { onChanged: () => load().catch(() => {}) }),
            r.status === "pending" && r.act_for.length ? h("details.inlineform", { open: !myOffer && !r.may_award }, h("summary", myOffer ? "Edit offer" : "Make offer"),
              offerForm(r, r.act_for, { current: myOffer, onSent: () => load().catch(() => {}) })) : null) : null,
          serving.length ? h("section", h("div.sectionhead", h("h2", "Booking")),
            h("p.muted.small", "Visible to the requester."),
            scheduleForm(r.uuid, r.schedule, { tenant: serving[0].uuid, onSaved: () => load().catch(() => {}) })) : null,
          h("section", h("div.sectionhead", h("h2", r.result_records.length === 1 ? "Result" : "Results")),
            r.result_records.length ? r.result_records.map((res) => h("article.result",
              h("p", mark(res.status === "original" ? "resolved" : "retracted", res.status === "original" ? "Result" : `Result (${res.status})`), " by ", h("strong", res.tenant_name || shortId(res.tenant_uuid)), " using ", h("code", res.method), h("span.muted", `, ${when(res.ctime)}`)),
              res.schema_violations.length ? h("div.notice.warn", h("strong", "Data does not match the output schema:"), h("ul", res.schema_violations.map((v) => h("li.small", v)))) : null,
              tree(res.data, 3))) : h("p.muted", open ? "No results yet." : "No results.")),
          notes),
        h("aside.stack",
          h("section", h("div.sectionhead", h("h3", "About")),
            h("dl.facts",
              h("dt", "Requested by"), h("dd", r.tenant_name || shortId(r.tenant_uuid), r.posted_by ? h("span.muted", ` (${r.posted_by})`) : null),
              h("dt", "Posted"), h("dd", when(r.ctime)),
              r.origin ? [h("dt", "Origin"), h("dd", h("a", { href: `#/instances/${r.origin.instance}` }, `Process ${r.origin.process_id}`))] : null,
              termFacts(r),
              r.handler ? [h("dt", r.status === "resolved" ? "Answered by" : "Handled by"), h("dd", h("a", { href: `#/instances/${r.handler}` }, r.served_by_name ? `Process of ${r.served_by_name}` : "Process instance"))] : null,
              h("dt", "ID"), h("dd.id", r.uuid))),
          r.schedule ? h("section", h("div.sectionhead", h("h3", "Schedule"), r.served_by ? h("a.small", { href: `#/tenants/${r.served_by}` }, "Tenant") : null),
            h("dl.facts", scheduleFacts(r.schedule))) : null,
          h("section", h("div.sectionhead", h("h3", "Status log")),
            h("ol.rows.history", r.status_log.map((entry) => h("li", h("time", { title: entry.at }, when(entry.at)), h("div.grow", mark(entry.status), entry.by ? h("span.muted", ` by ${entry.by}`) : null, entry.message ? h("div.small.muted", entry.message) : null))))))));
  };
  await load();
  ctx.onChanges((topics) => {
    if (!topics || topics.includes("requests") || topics.includes("results")) load().catch(() => {});
  });
  return host;
}
