// Priority, price, offers and schedules of requests: how they are shown
// and the small forms to set them.

import { h } from "./dom.js";
import { post, put, del } from "./api.js";
import { act, toast, field, mark } from "./widgets.js";
import { when } from "./format.js";

export const PRIORITIES = [["low", "Low"], ["normal", "Normal"], ["high", "High"], ["urgent", "Urgent"]];
const PRIORITY_LABEL = Object.fromEntries(PRIORITIES);
/** How a tenant picks the next of several requests waiting for it. */
export const PRIORITISATIONS = [["priority", "By priority"], ["fifo", "Oldest first"], ["lifo", "Newest first"], ["price", "Highest budget first"],
  ["deadline", "Earliest deadline first"], ["random", "Random"], ["select", "Chosen by the tenant"]];
export const PRIORITISATION_LABEL = Object.fromEntries(PRIORITISATIONS);
export const QOS = [["standard", "Standard"], ["critical_latency", "Low latency"], ["large_files", "Large files"]];
const QOS_LABEL = Object.fromEntries(QOS);

/** A quality of service other than the standard one, as a small tag. */
export function qosMark(qos) {
  if (!qos || qos === "standard") return null;
  return h("span.qos", QOS_LABEL[qos] || qos);
}

const amounts = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });

/** "280 EUR"; "no charge" for an offer without a price. */
export function money(amount, currency, none = "") {
  if (amount === null || amount === undefined) return none;
  return `${amounts.format(amount)} ${currency || ""}`.trim();
}

/** A priority that is not the normal one, as a word in its colour. */
export function priorityMark(priority) {
  if (!priority || priority === "normal") return null;
  return h("span", { class: `priority ${priority}` }, PRIORITY_LABEL[priority] || priority);
}

const dayTime = new Intl.DateTimeFormat(undefined, { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
const timeOnly = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" });

/** "Wed 2 Dec, 09:00 to 12:00", or both dates when the slot spans days. */
export function slot(from, until) {
  const start = from ? new Date(from) : null;
  const end = until ? new Date(until) : null;
  if (!start || Number.isNaN(start.getTime())) return end && !Number.isNaN(end.getTime()) ? `until ${dayTime.format(end)}` : "";
  if (!end || Number.isNaN(end.getTime())) return `from ${dayTime.format(start)}`;
  const sameDay = start.toDateString() === end.toDateString();
  return `${dayTime.format(start)} to ${sameDay ? timeOnly.format(end) : dayTime.format(end)}`;
}

/** One line on what the serving tenant has booked and promised. */
export function scheduleLine(schedule) {
  if (!schedule) return null;
  const booked = schedule.booked_from || schedule.booked_until ? `${schedule.resource ? `${schedule.resource}, ` : ""}${slot(schedule.booked_from, schedule.booked_until)}` : schedule.resource || "";
  const expected = schedule.expected_at ? `result expected ${dayTime.format(new Date(schedule.expected_at))}` : "";
  return [booked && `booked ${booked}`, expected].filter(Boolean).join("; ") || null;
}

/** How a request is given out, in a sentence. */
export function allocationText(r) {
  if (r.allocation !== "offers") return "First to reserve";
  const rule = { manual: "Manual choice", cheapest: "Cheapest offer", earliest: "Earliest offer" }[r.award] || "By offer";
  if (r.award !== "manual" && r.offers_until) return `${rule}, decision ${when(r.offers_until)}`;
  if (r.award !== "manual" && r.status === "pending") return `${rule}; the first acceptable offer wins`;
  return rule;
}

/** For a tenant about to make an offer: how the choice is made. */
export function offerRule(r) {
  const within = r.budget ? ` within the budget of ${money(r.budget.amount, r.budget.currency)}` : "";
  const when_ = r.offers_until ? ` Decision: ${when(r.offers_until)}.` : "";
  if (r.award === "cheapest") return `The cheapest offer${within} wins.${when_ || " The first acceptable offer wins."}`;
  if (r.award === "earliest") return `The offer with the earliest result${within} wins.${when_ || " The first acceptable offer wins."}`;
  return "The requester chooses among the offers.";
}

/** The facts of a request's terms, as dt/dd pairs for a `dl.facts`. */
export function termFacts(r) {
  return [
    r.priority && r.priority !== "normal" ? [h("dt", "Priority"), h("dd", priorityMark(r.priority))] : null,
    r.qos && r.qos !== "standard" ? [h("dt", "Service"), h("dd", QOS_LABEL[r.qos] || r.qos)] : null,
    r.needed_by ? [h("dt", "Needed by"), h("dd", when(r.needed_by))] : null,
    r.budget ? [h("dt", "Budget"), h("dd", money(r.budget.amount, r.budget.currency))] : null,
    r.allocation === "offers" ? [h("dt", "Allocation"), h("dd", allocationText(r))] : null,
    r.served_by_name ? [h("dt", "Assigned to"), h("dd", r.served_by_name, r.awarded && r.awarded.price !== null && r.awarded.price !== undefined ? h("span.muted", `, for ${money(r.awarded.price, r.awarded.currency)}`) : null)] : null,
  ];
}

// A date and time as an <input type="datetime-local"> wants it, and back
// to a time with the zone of this browser.
const pad = (n) => String(n).padStart(2, "0");
export function toLocalInput(value) {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}
export function fromLocalInput(local) {
  if (!local) return "";
  const date = new Date(local);
  if (Number.isNaN(date.getTime())) return local;
  const minutes = -date.getTimezoneOffset();
  return `${local}${minutes < 0 ? "-" : "+"}${pad(Math.floor(Math.abs(minutes) / 60))}:${pad(Math.abs(minutes) % 60)}`;
}

/** The offers of a request, with the means to accept or withdraw one. */
export function offersTable(r, { onChanged = () => {} } = {}) {
  if (!r.offers || !r.offers.length) {
    return h("p.muted", r.status === "pending" ? "No offers yet." : "No offers.");
  }
  const rows = r.offers.map((o) => {
    const accept = r.may_award && r.status === "pending" && o.status === "open"
      ? h("button", { type: "button", onclick: (e) => act(e.currentTarget, async () => { await post(`/api/v1/requests/${encodeURIComponent(r.uuid)}/award`, { offer: o.id }); toast("Offer accepted."); onChanged(); }) }, "Accept")
      : null;
    const withdraw = !accept && o.status === "open" && r.act_for && r.act_for.some((t) => t.uuid === o.tenant_uuid)
      ? h("button.quiet", { type: "button", onclick: (e) => act(e.currentTarget, async () => { await del(`/api/v1/offers/${encodeURIComponent(o.id)}`); onChanged(); }) }, "Withdraw")
      : null;
    return h("tr", { class: o.status === "open" || o.status === "accepted" ? null : "past" },
      h("td", h("strong", o.tenant_name || "A tenant"), o.note ? h("span.sub", o.note) : null),
      h("td.num", money(o.price, o.currency, "no charge"), o.within_budget ? null : h("span.sub", "over budget")),
      h("td", o.expected_at ? when(o.expected_at) : h("span.muted", "not specified")),
      h("td", mark({ open: "pending", accepted: "resolved", declined: "idle", withdrawn: "idle" }[o.status] || "idle", o.status.replace(/^./, (c) => c.toUpperCase()))),
      h("td.actions-cell", accept, withdraw));
  });
  return h("div.tablewrap", h("table", h("thead", h("tr", h("th", "Tenant"), h("th.num", "Price"), h("th", "Result expected"), h("th", "Status"), h("th", ""))), h("tbody", rows)));
}

/**
 * The form with which a tenant makes (or replaces) its offer.
 * `tenants` is the list of tenants the user can act for: [{uuid, name}].
 */
export function offerForm(r, tenants, { current = null, onSent = () => {} } = {}) {
  const currency = (r.budget && r.budget.currency) || (current && current.currency) || "EUR";
  const tenant = h("select", tenants.map((t) => h("option", { value: t.uuid, selected: current && current.tenant_uuid === t.uuid }, t.name)));
  const price = h("input", { type: "number", min: "0", step: "any", value: current && current.price !== null ? current.price : "", placeholder: "0", inputmode: "decimal" });
  const expected = h("input", { type: "datetime-local", value: toLocalInput(current && current.expected_at) });
  const note = h("input", { type: "text", value: (current && current.note) || "", maxlength: 500 });
  const problem = h("div.notice.bad", { role: "alert", hidden: true });
  const submit = h("button.primary", { type: "submit" }, current ? "Update offer" : "Make offer");
  const form = h("form.offerform", { novalidate: true },
    tenants.length > 1 ? field("Tenant", tenant) : null,
    h("div.halves.tight",
      field(`Price (${currency})`, price, { hint: r.budget ? `Budget: ${money(r.budget.amount, r.budget.currency)}.` : "Leave empty if there is no charge." }),
      field("Result expected", expected, { hint: r.needed_by ? `Needed by ${when(r.needed_by)}.` : null })),
    field("Note", note, { hint: "Optional, e.g. the slot offered." }),
    problem, h("div", submit));
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    problem.hidden = true;
    await act(submit, async () => {
      try {
        await post(`/api/v1/requests/${encodeURIComponent(r.uuid)}/offers`, { tenant_uuid: tenant.value, price: price.value === "" ? null : Number(price.value), currency, expected_at: fromLocalInput(expected.value) || null, note: note.value });
        toast("Offer made.");
        onSent();
      } catch (error) {
        problem.textContent = error.message;
        problem.hidden = false;
      }
    });
  });
  return form;
}

/** The form with which the serving tenant says what it booked and when
    the result can be expected. */
export function scheduleForm(requestId, schedule, { tenant = null, onSaved = () => {} } = {}) {
  const now = schedule || {};
  const resource = h("input", { type: "text", value: now.resource || "", placeholder: "SEM-EDX 2" });
  const from = h("input", { type: "datetime-local", value: toLocalInput(now.booked_from) });
  const until = h("input", { type: "datetime-local", value: toLocalInput(now.booked_until) });
  const expected = h("input", { type: "datetime-local", value: toLocalInput(now.expected_at) });
  const note = h("input", { type: "text", value: now.note || "", maxlength: 300 });
  const problem = h("div.notice.bad", { role: "alert", hidden: true });
  const submit = h("button", { type: "submit" }, schedule ? "Update" : "Save");
  const form = h("form.scheduleform", { novalidate: true },
    field("Resource", resource, { hint: "Instrument, room or person." }),
    h("div.halves.tight", field("From", from), field("Until", until)),
    field("Result expected", expected, { hint: "Update it if it changes." }),
    field("Note", note),
    problem, h("div", submit));
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    problem.hidden = true;
    await act(submit, async () => {
      try {
        const saved = await put(`/api/v1/requests/${encodeURIComponent(requestId)}/schedule`, {
          tenant_uuid: tenant || undefined, resource: resource.value, booked_from: fromLocalInput(from.value), booked_until: fromLocalInput(until.value),
          expected_at: fromLocalInput(expected.value), note: note.value,
        });
        toast("Saved.");
        onSaved(saved);
      } catch (error) {
        problem.textContent = error.message;
        problem.hidden = false;
      }
    });
  });
  return form;
}

/** A read-only summary of a schedule, as dt/dd pairs for a `dl.facts`. */
export function scheduleFacts(schedule) {
  if (!schedule) return [];
  return [
    schedule.resource ? [h("dt", "Resource"), h("dd", schedule.resource)] : null,
    schedule.booked_from || schedule.booked_until ? [h("dt", "Slot"), h("dd", slot(schedule.booked_from, schedule.booked_until))] : null,
    schedule.booking_ref ? [h("dt", "Reference"), h("dd.id", schedule.booking_ref)] : null,
    schedule.expected_at ? [h("dt", "Result expected"), h("dd", when(schedule.expected_at))] : null,
    schedule.note ? [h("dt", "Note"), h("dd", schedule.note)] : null,
    schedule.updated_at ? [h("dt", "Updated"), h("dd.muted", when(schedule.updated_at), schedule.updated_by ? ` by ${schedule.updated_by}` : "")] : null,
  ];
}

