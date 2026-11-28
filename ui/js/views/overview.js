// The overview: what needs someone's attention, and what happened lately.

import { h, mount } from "../lib/dom.js";
import { get } from "../lib/api.js";
import { pageHead, mark, empty } from "../lib/widgets.js";
import { ago, clock, plural, shortId } from "../lib/format.js";

function sentence(counts) {
  const parts = [];
  const link = (href, text) => h("a", { href }, text);
  if (counts.tasks_mine || counts.tasks_available) {
    const mine = counts.tasks_mine ? [link("#/tasks", plural(counts.tasks_mine, "task")), " assigned to you"] : null;
    const open = counts.tasks_available ? [link("#/tasks?view=available", plural(counts.tasks_available, "task")), " available"] : null;
    parts.push([mine, mine && open ? " and " : null, open, ". "]);
  } else {
    parts.push("No open tasks. ");
  }
  const out = counts.requests_pending + counts.requests_reserved;
  if (out) {
    parts.push([link("#/requests", plural(out, "request")), out === 1 ? " is" : " are", " open"]);
    if (counts.requests_unserved) parts.push([", ", link("#/requests?status=pending", `${counts.requests_unserved} of them`), " with no provider"]);
    parts.push(". ");
  }
  if (counts.incidents) parts.push([link("#/processes", plural(counts.incidents, "incident")), counts.incidents === 1 ? " needs" : " need", " attention. "]);
  parts.push([plural(counts.instances_active, "process instance"), counts.instances_active === 1 ? " is" : " are", " running; ",
    plural(counts.capabilities, "capability", "capabilities"), " registered, ", plural(counts.tenants_active, "tenant"), " active."]);
  return parts;
}

const ACTIVITY = {
  request: (e) => [mark(e.status || "pending", "Request"), " for ", h("a", { href: `#/requests/${e.id}` }, e.what), e.who && [" from ", e.who]],
  result: (e) => [mark("resolved", "Result"), " for ", h("a", { href: `#/requests/${e.id}` }, e.what), e.who && [" by ", e.who]],
  instance_started: (e) => [mark("active", "Started"), " ", h("a", { href: `#/instances/${e.id}` }, e.what), e.who && [" by ", e.who]],
  instance_completed: (e) => [mark("completed", "Completed"), " ", h("a", { href: `#/instances/${e.id}` }, e.what)],
  instance_canceled: (e) => [mark("canceled", "Cancelled"), " ", h("a", { href: `#/instances/${e.id}` }, e.what)],
  task_completed: (e) => [mark("created", "Task completed"), " ", h("a", { href: `#/instances/${e.id}` }, e.what), e.who && [" by ", e.who]],
};

function build(data, user) {
  const attention = [
    ...data.incidents.map((i) => h("li", h("div.grow", mark("incident", "Incident"), " in ", h("a", { href: `#/instances/${i.instance}` }, i.process_name || i.process_id), " at ", h("strong", i.element_name),
      h("div.small.muted", i.message)), h("time", ago(i.created_at)))),
    ...data.tasks.map((t) => h("li", h("div.grow", mark("created", t.assignee === user.username ? "Your task" : "Open task"), " ", h("a", { href: `#/tasks/${t.key}` }, t.name),
      h("div.small.muted", [t.process_name || t.process_id, t.business_key].filter(Boolean).join(", "))), h("time", ago(t.created_at)))),
    ...data.for_me.map((r) => h("li", h("div.grow", mark("pending", "Request for your tenant"), " ", h("a", { href: `#/requests/${r.uuid}` }, `${r.quantity} / ${r.methods.join(", ")}`),
      h("div.small.muted", `from ${r.tenant_name || shortId(r.tenant_uuid)}`)), h("time", ago(r.ctime)))),
    ...data.unserved.map((r) => h("li", h("div.grow", mark("retracted", "No provider"), " ", h("a", { href: `#/requests/${r.uuid}` }, `${r.quantity} / ${r.methods.join(", ")}`),
      h("div.small.muted", "Waiting for a tenant or process to offer this capability.")), h("time", ago(r.ctime)))),
  ];
  return [
    pageHead("Overview", h("span.lead", sentence(data.counts))),
    h("div.halves",
      h("section", h("div.sectionhead", h("h2", "Needs attention")),
        attention.length ? h("ul.rows", attention) : empty("Nothing needs attention", "Tasks, incidents and requests for your tenants appear here.")),
      h("section", h("div.sectionhead", h("h2", "Recent activity")),
        data.activity.length
          ? h("ul.rows", data.activity.map((e) => h("li", h("time", { title: e.at }, clock(e.at)), h("div.grow", (ACTIVITY[e.kind] || (() => [e.kind]))(e)))))
          : empty("No activity yet", ["Deploy a process under ", h("a", { href: "#/processes" }, "Processes"), " or post a request under ", h("a", { href: "#/requests" }, "Requests"), "."]))),
  ];
}

export async function overview(ctx) {
  ctx.title("Overview");
  const host = h("div");
  const load = async () => mount(host, build(await get("/api/v1/overview"), ctx.user));
  await load();
  ctx.onChanges(() => load().catch(() => {}));
  return host;
}
