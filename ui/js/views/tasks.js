// The task list: what people have to do, with the form to do it. That is
// the steps of processes that wait for a person, and the requests for the
// tenants a person belongs to. To whoever does the work they are alike.

import { h, mount } from "../lib/dom.js";
import { get, post } from "../lib/api.js";
import { pageHead, tabs, mark, empty, tree, toast, act, failure } from "../lib/widgets.js";
import { ago, when } from "../lib/format.js";
import { renderForm } from "../forms/render.js";
import { journal, releaseFiles } from "../lib/journal.js";
import { workDetail, workState } from "./work.js";
import { priorityMark } from "../lib/terms.js";

const VIEWS = [["mine", "Mine"], ["available", "Available"], ["open", "All open"], ["done", "Done"]];

/** The requests among `work` that belong under the tab `view`. */
const WORK_IN = {
  mine: (w) => w.state === "mine",
  available: (w) => w.state === "open" || w.state === "offers",
  open: () => true,
  done: () => false,
};

export async function tasks(ctx, selectedKey, selectedWork = null) {
  ctx.title("Tasks");
  ctx.onLeave(releaseFiles);
  let view = ctx.query.view || (selectedKey || selectedWork ? "open" : "mine");
  const list = h("div.master-list");
  const detail = h("div.master-detail");
  // On a narrow screen the list makes way for what was chosen from it.
  const host = h("div", pageHead("Tasks", "Process tasks and requests for your tenants."),
    h("div", { class: selectedKey || selectedWork ? "master chosen" : "master" }, list, detail));
  let shownKey = null;
  let dirty = false;

  async function loadList() {
    const [counts, work] = await Promise.all([
      Promise.all(VIEWS.slice(0, 3).map(([id]) => get("/api/v1/tasks", { view: id, limit: 1 }))),
      get("/api/v1/work").catch(() => []),
    ]);
    const total = (i) => counts[i].total + work.filter(WORK_IN[VIEWS[i][0]]).length;
    if (!ctx.query.view && view === "mine" && !selectedKey && !selectedWork && total(0) === 0 && total(1) > 0) view = "available";
    const data = await get("/api/v1/tasks", { view, limit: 200 });
    // Requests first: they are sorted by urgency, tasks by age.
    const rows = [
      ...work.filter(WORK_IN[view]).map((w) => h("li", h("a", { href: `#/work/${w.request.uuid}`, "aria-current": w.request.uuid === selectedWork ? "true" : null },
        h("span.pick-title", `${w.request.quantity} / ${w.methods.join(", ")}`, " ", priorityMark(w.request.priority)),
        h("span.pick-sub", `Request for ${w.tenant.name}, from ${w.asked_by}`),
        h("span.pick-meta", workState(w), ", ", ago(w.request.ctime))))),
      ...data.items.map((t) => h("li", h("a", { href: `#/tasks/${t.key}`, "aria-current": t.key === selectedKey ? "true" : null },
        h("span.pick-title", t.name),
        h("span.pick-sub", [t.process_name || t.process_id, t.business_key].filter(Boolean).join(", ")),
        h("span.pick-meta", t.state === "created" ? (t.assignee ? `assigned to ${t.assignee}` : `for ${[...t.candidate_groups, ...t.candidate_users].join(", ") || "anyone"}`) : `completed by ${t.completed_by || "?"}`, ", ", ago(t.completed_at || t.created_at))))),
    ];
    mount(list,
      tabs(VIEWS.map(([id, label], i) => ({ id, label, count: i < 3 ? total(i) : undefined })), view, (id) => {
        view = id;
        loadList();
      }),
      rows.length
        ? h("ul.picklist", rows)
        : empty({ mine: "No tasks assigned to you", available: "No available tasks", open: "No open tasks", done: "No completed tasks" }[view],
          view === "mine" ? "Claim tasks under Available." : "Process tasks and requests for your tenants appear here."));
  }

  // `background`: a refresh nobody asked for. It must not replace a form
  // that somebody started to fill in while the refresh was on its way.
  async function loadDetail(background = false) {
    if (selectedWork) {
      const shown = shownKey === selectedWork;
      shownKey = selectedWork;
      await workDetail(ctx, detail, selectedWork, {
        keep: () => background && dirty && shown,
        onDirty: (flag) => { dirty = flag; },
        onDone: () => { selectedWork = null; ctx.go("#/tasks"); },
      });
      return;
    }
    if (!selectedKey) {
      mount(detail, h("p.empty", "Select a task."));
      return;
    }
    let task;
    try {
      task = await get(`/api/v1/tasks/${encodeURIComponent(selectedKey)}`);
    } catch (error) {
      mount(detail, failure(error));
      return;
    }
    if (background && dirty && shownKey === task.key) return;
    shownKey = task.key;
    dirty = false;
    const open = task.state === "created";
    const mine = task.assignee === ctx.user.username;
    const others = open && task.assignee && !mine && !ctx.user.is_admin;
    const form = task.form
      ? renderForm(task.form, { data: open ? task.variables : { ...task.variables, ...(task.submitted || {}) }, evaluate: { task: task.key }, uploadTarget: { kind: "form", id: task.key }, readOnly: !open || others, onChange: () => { dirty = true; } })
      : null;
    const extra = !task.form && open ? h("textarea.code", { rows: 4, placeholder: "{\n  \"approved\": true\n}", "aria-label": "Variables as JSON" }) : null;
    const problem = h("div.notice.bad", { role: "alert", hidden: true });

    const complete = h("button.primary", { type: "submit", disabled: others }, "Complete task");
    const claim = !task.assignee
      ? h("button", { type: "button", onclick: (e) => act(e.target, async () => { await post(`/api/v1/tasks/${encodeURIComponent(task.key)}/claim`); toast("Claimed."); }) }, "Claim")
      : mine || ctx.user.is_admin
        ? h("button", { type: "button", onclick: (e) => act(e.target, async () => { await post(`/api/v1/tasks/${encodeURIComponent(task.key)}/unclaim`); toast("Released."); }) }, "Release")
        : null;
    const body = h("form.stack", { novalidate: true },
      form ? form.node : extra ? h("div.field", h("div.label", "Variables"), h("div.hint", "Optional JSON. This task has no form."), extra) : null,
      problem,
      open ? h("div.actions", complete, claim) : null);
    body.addEventListener("submit", async (event) => {
      event.preventDefault();
      problem.hidden = true;
      let variables = {};
      try {
        variables = form ? form.data() : extra && extra.value.trim() ? JSON.parse(extra.value) : {};
      } catch {
        problem.textContent = "Invalid JSON.";
        problem.hidden = false;
        return;
      }
      complete.disabled = true;
      try {
        await post(`/api/v1/tasks/${encodeURIComponent(task.key)}/complete`, { variables });
        dirty = false;
        toast(`Completed: ${task.name}`);
        selectedKey = null;
        if (location.hash !== "#/tasks") ctx.go("#/tasks");
      } catch (error) {
        const loose = form && error.fields.length ? form.setErrors(error.fields) : [error.message];
        if (loose.length || !form) {
          problem.textContent = loose.join("; ") || error.message;
          problem.hidden = false;
        } else {
          problem.textContent = "Check the highlighted fields.";
          problem.hidden = false;
        }
      } finally {
        complete.disabled = others;
      }
    });

    mount(detail,
      h("a.backlink", { href: "#/tasks" }, "All tasks"),
      h("header.detail-head",
        h("h2", task.name),
        h("p.muted", h("a", { href: `#/instances/${task.instance}` }, task.process_name || task.process_id), task.business_key ? `, ${task.business_key}` : "", ", created ", ago(task.created_at)),
        h("p", open ? mark("created", task.assignee ? (mine ? "Assigned to you" : `Assigned to ${task.assignee}`) : `Open to ${[...task.candidate_groups, ...task.candidate_users].join(", ") || "anyone"}`) : mark("completed", `Completed by ${task.completed_by} on ${when(task.completed_at)}`),
          task.due_date ? h("span.muted", `, due ${when(task.due_date)}`) : null),
        // A step of a tenant's own workflow: say what it is for.
        task.variables.request && task.variables.request.asked_by ? h("p.muted.small", "Handled by ", h("strong", (task.tenant && task.tenant.name) || "your tenant"), " for a request from ", task.variables.request.asked_by, ". ", h("a", { href: `#/requests/${task.variables.request.uuid}` }, "Open request")) : null),
      others ? h("p.notice", `Assigned to ${task.assignee}.`) : null,
      body,
      journal("task", task.key, { user: ctx.user, title: "Notes and files", readOnly: others }),
      h("details.context", h("summary", "Process variables"), tree(task.variables, 1)));
  }

  await Promise.all([loadList(), loadDetail()]);
  ctx.onChanges((topics) => {
    if (topics && !["tasks", "instances", "requests", "offers", "tenants"].some((t) => topics.includes(t))) return;
    loadList().catch(() => {});
    // Do not replace a form somebody is filling in.
    const selected = selectedWork || selectedKey;
    if (!dirty || !selected || shownKey !== selected) loadDetail(true).catch(() => {});
  });
  return host;
}
