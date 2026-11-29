// One process instance: where it is, what it waits for, what happened.

import { h, mount } from "../lib/dom.js";
import { get, post, patch, getBlob } from "../lib/api.js";
import { pageHead, mark, tree, toast, act, confirmDialog, formDialog, field, exportForNomad } from "../lib/widgets.js";
import { journal, releaseFiles } from "../lib/journal.js";
import { ago, when, clock, duration, shortId, download } from "../lib/format.js";
import { fromXml } from "../bpmn/model.js";
import { createViewer } from "../bpmn/viewer.js";
import { priorityMark, scheduleLine, money } from "../lib/terms.js";

/** Where a request stands, for whoever waits for it: who has it, what
    was booked, when the result is expected, what it costs. */
function standing(r) {
  if (!r) return null;
  const parts = [];
  if (r.status === "pending" && r.allocation === "offers") parts.push(r.open_offers ? `collecting offers (${r.open_offers})` : "waiting for offers");
  else if (r.status === "pending" && !r.served) parts.push("no provider");
  if (r.served_by_name) parts.push(`${r.status === "resolved" ? "by" : "with"} ${r.served_by_name}`);
  if (r.awarded && r.awarded.price !== null && r.awarded.price !== undefined) parts.push(money(r.awarded.price, r.awarded.currency));
  if (r.status === "reserved" && scheduleLine(r.schedule)) parts.push(scheduleLine(r.schedule));
  return parts.length ? parts.join("; ") : null;
}

const HISTORY = {
  instance_started: () => "Instance started",
  instance_completed: () => "Instance completed",
  instance_canceled: (d) => `Instance cancelled${d && d.reason ? `: ${d.reason}` : ""}`,
  activated: () => "Entered",
  completed: () => "Left",
  waiting: (d) => ({ user_task: "Waiting for a person", request: "Request posted", timer: "Waiting for timer", message: "Waiting for message", child: "Called process started", multi_instance: `Repeating for ${d && d.ref} items` }[d && d.on] || "Waiting"),
  incident: (d) => `Incident: ${(d && d.message) || ""}`,
  incident_resolved: () => "Incident resolved, retrying",
  timer_fired: () => "Timer fired",
  interrupted: () => "Interrupted by timeout",
  message_received: () => "Message received",
  result_posted: () => "Result posted",
  schedule_recorded: (d) => `Booking recorded${d && d.resource ? `: ${d.resource}` : ""}`,
  variables_changed: (d) => `Variables changed by ${d && d.by}: ${((d && d.names) || []).join(", ")}`,
  boundary_not_armed: (d) => `Timeout could not be set: ${(d && d.message) || ""}`,
};

export async function instanceView(ctx, key) {
  let data = await get(`/api/v1/instances/${encodeURIComponent(key)}`);
  if (!data) throw new Error("Process instance not found.");
  const definition = await get(`/api/v1/definitions/${encodeURIComponent(data.definition_key)}`);
  const model = fromXml(definition.xml);
  const names = new Map(model.elements.map((e) => [e.id, e.name || e.id]));
  const label = data.business_key || `Instance of ${when(data.started_at)}`;
  ctx.title(`${label}, ${data.process_name || data.process_id}`);
  let focus = null;
  let replays = await get(`/api/v1/instances/${encodeURIComponent(key)}/replays`).catch(() => ({ replays: [], replay_of: null }));
  // Looking back: the position in the history the diagram shows, or null
  // for the present.
  let step = null;
  ctx.onLeave(releaseFiles);
  const notes = journal("instance", key, { user: ctx.user });
  const playback = h("div.playback");

  /** The state of the diagram after the first `count` history entries. */
  function stateAt(count) {
    const timeline = [...data.audit].reverse().slice(0, count);
    const elements = Object.create(null);
    const flows = Object.create(null);
    for (const entry of timeline) {
      if (!entry.element) continue;
      if (entry.kind === "flow") flows[entry.element] = (flows[entry.element] || 0) + 1;
      if (entry.kind !== "activated" && entry.kind !== "completed") continue;
      const seen = elements[entry.element] || (elements[entry.element] = { activated: 0, completed: 0 });
      seen[entry.kind] += 1;
    }
    const tokens = Object.entries(elements).filter(([, seen]) => seen.activated > seen.completed).map(([element]) => ({ element, state: "ready" }));
    return { activity: { elements, flows }, tokens, last: timeline[timeline.length - 1] };
  }

  function tools() {
    return [
      replays.replay_of ? null : h("button", { type: "button", title: "Re-run from the record without contacting tenants or people", onclick: (e) => act(e.currentTarget, async () => {
        const outcome = await post(`/api/v1/instances/${encodeURIComponent(key)}/replay`);
        toast(outcome.same_path ? "Replay took the same path." : "Replay took a different path.", !outcome.same_path);
        ctx.go(`#/instances/${outcome.replay}`);
      }) }, "Replay"),
      h("button", { type: "button", title: "Process, forms, data and history in one file", onclick: (e) => act(e.currentTarget, async () => {
        download(`${key}.record.json`, await getBlob(`/api/v1/instances/${encodeURIComponent(key)}/record`), "application/json");
      }) }, "Download record"),
      h("button", { type: "button", onclick: (e) => act(e.currentTarget, () => exportForNomad({ instance: key })) }, "Export for NOMAD"),
    ].filter(Boolean);
  }

  function replayNotice() {
    const info = replays.replay_of;
    if (!info) return null;
    const outcome = info.outcome;
    return h("div", { class: outcome && outcome.same_path ? "notice good" : "notice warn" },
      h("strong", "Replay. "), "Run from the record of ", h("a", { href: `#/instances/${info.source}` }, "the original"),
      ". ",
      outcome ? (outcome.same_path ? "Took the same path." : "Took a different path.") : "",
      outcome && !outcome.same_variables ? ` Variables that differ: ${outcome.changed_variables.join(", ")}.` : outcome ? " Variables are the same." : "",
      outcome && outcome.stopped_at.length ? ` Record ended at: ${outcome.stopped_at.join(", ")}.` : "",
      outcome && outcome.differences.length ? h("ul", outcome.differences.map((d) => h("li.small", d))) : null);
  }

  const side = h("aside.stack");
  const lower = h("div.stack");
  const head = h("div");
  const viewer = createViewer(model, { withLegend: true, onSelect: (id) => { focus = id; draw(); } });

  async function editVariables() {
    const area = h("textarea.code", { rows: 10, value: JSON.stringify(data.variables, null, 2) });
    const done = await formDialog({
      title: "Edit variables", large: true, submitLabel: "Save",
      body: field("Variables", area, { hint: "JSON. Set a variable to null to remove it." }),
      submit: async () => {
        let next;
        try {
          next = JSON.parse(area.value);
        } catch {
          throw new Error("Invalid JSON.");
        }
        const changes = {};
        for (const [name, value] of Object.entries(next)) if (JSON.stringify(value) !== JSON.stringify(data.variables[name])) changes[name] = value;
        for (const name of Object.keys(data.variables)) if (!(name in next)) changes[name] = null;
        await patch(`/api/v1/instances/${encodeURIComponent(key)}/variables`, { variables: changes });
      },
    });
    if (done) toast("Variables saved.");
  }

  function waitingRow(token) {
    const where = h("strong", token.name || token.element);
    const iteration = token.iteration ? h("span.muted", ` (item ${token.iteration})`) : null;
    switch (token.state) {
      case "user_task":
        return h("li", h("div.grow", mark("user_task", "User task"), " at ", where, iteration), h("a", { href: `#/tasks/${token.ref}` }, "Open task"));
      case "request": {
        const note = standing(data.requests.find((r) => r.uuid === token.ref));
        return h("li", h("div.grow", mark("request", "Request"), " at ", where, iteration, note ? h("div.small.muted", note) : null), h("a", { href: `#/requests/${token.ref}` }, "Open request"));
      }
      case "child":
        return h("li", h("div.grow", mark("child", "Called process"), " at ", where, iteration), h("a", { href: `#/instances/${token.ref}` }, "Open instance"));
      case "timer":
        return h("li", h("div.grow", mark("timer", "Timer"), " at ", where, h("span.muted", `, due ${when(token.ref)}`)));
      case "message":
        return h("li", h("div.grow", mark("message", "Message "), h("code", token.ref), " at ", where));
      case "incident":
        return h("li", h("div.grow", mark("incident", "Incident"), " at ", where, iteration, h("div.small", token.message)),
          h("button", { type: "button", onclick: (e) => act(e.target, async () => { await post(`/api/v1/incidents/${encodeURIComponent(token.ref)}/retry`); toast("Retrying."); }) }, "Retry"));
      case "multi_instance":
        return h("li", h("div.grow", mark("multi_instance", "Repeating"), " at ", where, h("span.muted", `, ${token.ref.done} of ${token.ref.total} done`)));
      default:
        return h("li", h("div.grow", mark(token.state), " at ", where));
    }
  }

  function draw() {
    const active = data.state === "active";
    viewer.setTitle(data.process_name || data.process_id, [
      ["Instance", label], ["Version", String(data.version)], ["Started", when(data.started_at)],
      ["Started by", data.started_by], [active ? "Running for" : "Duration", duration(data.started_at, data.ended_at)],
    ]);
    const total = data.audit.length;
    if (step !== null && step >= total) step = null;
    const past = step === null ? null : stateAt(step);
    if (past) viewer.setActivity(past.activity, past.tokens);
    else viewer.setActivity(data.activity, active ? data.tokens : []);
    const slider = h("input", { type: "range", min: "1", max: String(total), value: String(step === null ? total : step), "aria-label": "Position in the history" });
    slider.addEventListener("input", () => { step = Number(slider.value) >= total ? null : Number(slider.value); draw(); slider.focus(); });
    const described = past && past.last ? `${(HISTORY[past.last.kind] || (() => past.last.kind))(past.last.detail)}${past.last.element ? ` at ${names.get(past.last.element) || past.last.element}` : ""}, ${clock(past.last.at)}` : "";
    playback.replaceChildren(...(total > 1 ? [
      h("span.label", "Timeline"), slider,
      h("span.muted.small", past ? `Step ${step} of ${total}: ${described}` : "Now. Drag to step back."),
      past ? h("button.quiet", { type: "button", onclick: () => { step = null; draw(); } }, "Back to now") : null,
    ].filter(Boolean) : []));
    mount(head, pageHead(label,
      h("span", active ? (data.incidents ? mark("incident", "Incident") : mark("active", "Running")) : mark(data.state),
        h("span.muted", `, ${data.process_name || data.process_id}, version ${data.version}`)),
      [...tools(), active ? h("button.danger", { type: "button", onclick: async () => {
        if (await confirmDialog("Cancel this instance?", "Open tasks are withdrawn and pending requests are retracted. This cannot be undone.", "Cancel instance")) {
          await post(`/api/v1/instances/${encodeURIComponent(key)}/cancel`).catch((error) => toast(error.message, true));
        }
      } }, "Cancel instance") : null].filter(Boolean),
      [h("a", { href: "#/processes" }, "Processes"), " / ", h("a", { href: `#/processes/${encodeURIComponent(data.process_id)}` }, data.process_name || data.process_id)]));

    const tokens = data.tokens.filter((t) => active);
    mount(side,
      replayNotice(),
      replays.replays.length ? h("section", h("div.sectionhead", h("h3", "Replays")),
        h("ul.rows", replays.replays.map((r) => h("li", h("div.grow", r.outcome && r.outcome.same_path ? mark("resolved", "Same path") : mark("incident", "Different path"), " ", h("a", { href: `#/instances/${r.instance}` }, when(r.created_at)), r.created_by ? h("span.muted", ` by ${r.created_by}`) : null))))) : null,
      h("section", h("div.sectionhead", h("h2", active ? "Waiting for" : "Outcome")),
        active
          ? tokens.length ? h("ul.rows", tokens.map(waitingRow)) : h("p.muted", "Nothing. The instance is running.")
          : h("p", data.state === "completed" ? "Completed" : "Cancelled", h("span.muted", ` ${when(data.ended_at)}`))),
      data.parent || data.trigger_request ? h("section", h("div.sectionhead", h("h3", "Started by")),
        data.parent ? h("p", "Step of ", h("a", { href: `#/instances/${data.parent}` }, "another instance"), ".") : null,
        data.trigger_request ? h("p", "Request ", h("a", { href: `#/requests/${data.trigger_request}` }, shortId(data.trigger_request)), ".") : null) : null,
      h("section", h("div.sectionhead", h("h3", "Variables"), active ? h("button.quiet", { type: "button", onclick: editVariables }, "Edit") : null),
        Object.keys(data.variables).length ? tree(data.variables, 1) : h("p.muted", "None.")));

    const audit = focus ? data.audit.filter((a) => a.element === focus) : data.audit;
    mount(lower,
      data.requests.length ? h("section", h("div.sectionhead", h("h2", "Requests")),
        h("ul.rows", data.requests.map((r) => h("li", h("div.grow", mark(r.status), " ", h("a", { href: `#/requests/${r.uuid}` }, `${r.quantity} / ${r.methods.join(", ")}`), " ", priorityMark(r.priority),
          r.origin && r.origin.instance === key ? h("span.muted", ` at ${names.get(r.origin.element) || r.origin.element}`) : h("span.muted", " answered by this instance"),
          standing(r) ? h("div.small.muted", standing(r)) : null), h("time", ago(r.ctime)))))) : null,
      data.children.length ? h("section", h("div.sectionhead", h("h2", "Called processes")),
        h("ul.rows", data.children.map((c) => h("li", h("div.grow", mark(c.state), " ", h("a", { href: `#/instances/${c.key}` }, c.process_name || c.process_id)), h("time", ago(c.started_at)))))) : null,
      h("section", h("div.sectionhead", h("h2", focus ? `History of “${names.get(focus) || focus}”` : "History"),
        focus ? h("button.quiet", { type: "button", onclick: () => { focus = null; draw(); } }, "Show all") : h("span.muted.small", "Click an element to filter.")),
        audit.length ? h("ol.rows.history", audit.map((a) => h("li", h("time", { title: a.at }, clock(a.at)),
          h("div.grow", (HISTORY[a.kind] || (() => a.kind))(a.detail), a.element && !focus && !a.kind.startsWith("instance_") ? [h("span.muted", " at "), names.get(a.element) || a.element] : null)))) : h("p.muted", "No history for this element."),
        data.audit_total > data.audit.length ? h("p.muted.small", `Showing the latest ${data.audit.length} of ${data.audit_total} entries.`) : null));
  }

  draw();
  ctx.onChanges(async (topics) => {
    if (topics && !topics.some((t) => ["instances", "audit", "tasks", "requests", "incidents"].includes(t))) return;
    try {
      data = await get(`/api/v1/instances/${encodeURIComponent(key)}`);
      replays = await get(`/api/v1/instances/${encodeURIComponent(key)}/replays`);
      draw();
    } catch {
      // Keep what is shown.
    }
  });

  return h("div", head, viewer.node, playback, h("div.split.below-sheet", h("div.stack", lower, notes), side));
}
