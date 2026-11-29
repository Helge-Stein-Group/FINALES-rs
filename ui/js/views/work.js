// A request that people answer: what is asked, the form to answer with,
// the offer to make if it asks for offers, and what was booked for it.

import { h, mount } from "../lib/dom.js";
import { get, post } from "../lib/api.js";
import { mark, tree, toast, act, failure } from "../lib/widgets.js";
import { ago, when } from "../lib/format.js";
import { journal } from "../lib/journal.js";
import { renderForm } from "../forms/render.js";
import { valueEditor } from "./requests.js";
import { priorityMark, money, offerForm, scheduleForm, offerRule } from "../lib/terms.js";

/** In a list: what can be done about a request for a human tenant. */
export function workState(w) {
  return { open: "open", mine: "claimed by you", taken: `claimed by ${w.taken_by}`, offers: w.offer ? "offer made" : "asks for offers" }[w.state] || w.state;
}

/**
 * Fills `host` with the request `id` as a member of a human tenant sees
 * it. `onDirty(flag)` tells the caller when a form holds unsaved input,
 * `onDone()` when the request is answered or no longer theirs.
 */
export async function workDetail(ctx, host, id, { onDirty = () => {}, onDone = () => {}, keep = () => false } = {}) {
  let item;
  try {
    item = await get(`/api/v1/work/${encodeURIComponent(id)}`);
  } catch (error) {
    if (error.status === 409 || error.status === 403 || error.status === 404) {
      mount(host, h("p.empty", h("strong", "Request no longer available"), "It was answered, claimed or retracted. ", h("a", { href: `#/requests/${id}` }, "Open request")));
    } else mount(host, failure(error));
    return;
  }
  // Somebody started typing while this was on its way: leave their form.
  if (keep()) return;
  onDirty(false);
  const r = item.request;
  const again = () => workDetail(ctx, host, id, { onDirty, onDone }).catch(() => {});
  const method = h("select", { "aria-label": "Method" }, item.methods.map((m) => h("option", { value: m }, m)));
  const reserved = r.status === "reserved";
  const mine = item.state === "mine";
  const offers = item.state === "offers";
  const others = item.state === "taken" && !ctx.user.is_admin;

  const head = h("header.detail-head",
    h("h2", `${r.quantity} / ${item.methods.join(", ")}`),
    h("p.muted", "Request for ", h("strong", item.tenant.name), ", from ", item.asked_by, " ", ago(r.ctime), ". ", h("a", { href: `#/requests/${id}` }, "Open request")),
    h("p.statusline",
      offers ? mark("pending", "Asks for offers") : item.state === "open" ? mark("pending", reserved ? `With ${item.tenant.name}` : "Open") : mine ? mark("created", "Claimed by you") : mark("reserved", `Claimed by ${item.taken_by}`),
      r.priority !== "normal" ? [h("span.muted", "Priority "), priorityMark(r.priority)] : null,
      r.needed_by ? h("span.muted", `Needed by ${when(r.needed_by)}`) : null,
      r.budget ? h("span.muted", `Budget ${money(r.budget.amount, r.budget.currency)}`) : null,
      r.awarded && r.awarded.price !== null && r.awarded.price !== undefined ? h("span.muted", `Agreed: ${money(r.awarded.price, r.awarded.currency)}`) : null));

  const asked = h("section", h("h3", "Parameters"), tree(item.parameters[item.methods[0]], 3));
  const parts = [h("a.backlink", { href: "#/tasks" }, "All tasks"), head, item.instructions ? h("div.notice", h("strong", "Instructions. "), item.instructions) : null, asked];

  if (offers) {
    parts.push(h("section", h("h3", "Your offer"),
      h("p.muted.small", `${offerRule(r)}`),
      item.offer ? h("p", "You offered ", h("strong", money(item.offer.price, item.offer.currency, "to do it at no charge")), item.offer.expected_at ? `, result expected ${when(item.offer.expected_at)}` : "", ".") : null,
      offerForm({ ...r, uuid: id }, [item.tenant], { current: item.offer, onSent: again })));
  } else {
    // The answer: the tenant's own form if it has one, else the form its
    // spec gives (the server makes it from the capability's result).
    const slot = h("div");
    const problem = h("div.notice.bad", { role: "alert", hidden: true });
    let collect = () => ({});
    let setErrors = () => [];
    const viaForm = Boolean(item.form);
    if (viaForm) {
      const form = renderForm(item.form.schema, {
        data: item.context, evaluate: item.form.id ? { form_id: item.form.id } : { form: item.form.schema }, uploadTarget: { kind: "request", id },
        readOnly: others, onChange: () => onDirty(true),
      });
      collect = () => form.data();
      setErrors = (fields) => form.setErrors(fields);
      mount(slot, item.form.generated ? h("p.muted.small", "Generated from the capability's result schema.") : null, form.node);
    } else {
      const loadEditor = async () => {
        const capability = await get(`/api/v1/capabilities/${encodeURIComponent(r.quantity)}/${encodeURIComponent(method.value)}`);
        const editor = valueEditor(capability.json_schema_result_output);
        editor.node.addEventListener("input", () => onDirty(true));
        collect = () => editor.value();
        mount(slot, h("p.muted.small", "Generated from the capability's result schema."), editor.node);
      };
      method.addEventListener("change", () => loadEditor().catch((error) => mount(slot, failure(error))));
      await loadEditor();
    }
    const submit = h("button.primary", { type: "submit", disabled: others }, "Post result");
    const take = item.state === "open"
      ? h("button", { type: "button", onclick: (e) => act(e.currentTarget, async () => { await post(`/api/v1/work/${encodeURIComponent(id)}/take`, { tenant_uuid: item.tenant.uuid }); toast("Claimed."); again(); }) }, "Claim")
      : mine ? h("button", { type: "button", onclick: (e) => act(e.currentTarget, async () => { await post(`/api/v1/work/${encodeURIComponent(id)}/release`); toast("Released."); again(); }) }, "Release") : null;
    const form = h("form.stack", { novalidate: true },
      h("h3", "Result"),
      !viaForm && item.methods.length > 1 ? h("label.field", h("span.label", "Method"), method) : null,
      slot, problem, h("div.actions", submit, take));
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      problem.hidden = true;
      let data;
      try {
        data = collect();
      } catch {
        problem.textContent = "Invalid JSON.";
        problem.hidden = false;
        return;
      }
      await act(submit, async () => {
        try {
          if (viaForm) await post(`/api/v1/work/${encodeURIComponent(id)}/answer`, { tenant_uuid: item.tenant.uuid, method: method.value, variables: data });
          else {
            await post("/results/", {
              data, quantity: r.quantity, method: [method.value],
              parameters: { [method.value]: item.parameters[method.value] }, tenant_uuid: item.tenant.uuid, request_uuid: id,
            });
          }
          onDirty(false);
          toast("Result posted.");
          onDone();
        } catch (error) {
          const loose = error.fields && error.fields.length ? setErrors(error.fields) : [error.message];
          problem.textContent = loose.length ? loose.join("; ") : "Check the highlighted fields.";
          problem.hidden = false;
        }
      });
    });
    parts.push(others ? h("p.notice", `Claimed by ${item.taken_by}.`) : null, form);
    if (reserved && !others) {
      parts.push(h("details.inlineform", { open: Boolean(r.schedule) },
        h("summary", r.schedule ? "Booking" : "Add booking"),
        h("p.muted.small", "Visible to the requester.",
          r.schedule && r.schedule.updated_at ? ` Last updated ${when(r.schedule.updated_at)}${r.schedule.updated_by ? ` by ${r.schedule.updated_by}` : ""}.` : ""),
        scheduleForm(id, r.schedule, { tenant: item.tenant.uuid, onSaved: again })));
    }
  }
  parts.push(journal("request", id, { user: ctx.user, title: "Notes and files", readOnly: others }));
  mount(host, parts);
}
