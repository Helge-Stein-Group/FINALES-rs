// Small reusable pieces of interface.

import { h, mount, icon } from "./dom.js";
import { getBlob } from "./api.js";

export function toast(message, bad = false) {
  let host = document.getElementById("toasts");
  if (!host) {
    host = h("div", { id: "toasts", role: "status", "aria-live": "polite" });
    document.body.append(host);
  }
  const note = h("div", { class: bad ? "toast bad" : "toast" }, message);
  host.append(note);
  setTimeout(() => note.remove(), bad ? 8000 : 3500);
}

/** Runs an action from a button: disables it meanwhile, reports failure. */
export async function act(button, action) {
  if (button) button.disabled = true;
  try {
    return await action();
  } catch (error) {
    if (error.name !== "AbortError") toast(error.message, true);
    return undefined;
  } finally {
    if (button) button.disabled = false;
  }
}

/** Downloads the NOMAD upload for `query` ({instance}, {request} or {all}). */
export async function exportForNomad(query) {
  const blob = await getBlob("/api/v1/export/nomad", query);
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = "finales-export.zip";
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
  toast("Downloaded finales-export.zip.");
}

export function pageHead(title, description, actions = [], crumbs = null) {
  return h("header.pagehead",
    h("div", crumbs && h("nav.crumbs", { "aria-label": "Breadcrumb" }, crumbs), h("h1", title), description && h("p", description)),
    actions.length ? h("div.actions", actions) : null);
}

export function empty(title, text, action = null) {
  return h("div.empty", h("strong", title), text, action && h("p", action));
}

export function failure(error) {
  return h("div.notice.bad", { role: "alert" }, error.message || String(error));
}

/** Tabs that switch a filter: [{id, label, count}]. */
export function tabs(items, selected, onSelect) {
  return h("div.tabs", { role: "tablist" }, items.map((item) =>
    h("button", { role: "tab", type: "button", "aria-selected": String(item.id === selected), onclick: () => onSelect(item.id) },
      item.label, item.count !== undefined && item.count !== null ? h("span.count.muted", String(item.count)) : null)));
}

/** A table from column definitions: [{label, cell(row), class}]. */
export function table(columns, rows, { onRow, emptyText = "No entries." } = {}) {
  if (!rows.length) return h("p.empty", emptyText);
  return h("div.tablewrap", h("table",
    h("thead", h("tr", columns.map((c) => h("th", { class: c.class || null, scope: "col" }, c.label)))),
    h("tbody", rows.map((row) => {
      const tr = h("tr", { class: onRow ? "link" : null }, columns.map((c) => h("td", { class: c.class || null }, c.cell(row))));
      if (onRow) {
        tr.tabIndex = 0;
        const go = (event) => {
          if (event.target.closest("a, button, input, select")) return;
          onRow(row);
        };
        tr.addEventListener("click", go);
        tr.addEventListener("keydown", (event) => event.key === "Enter" && go(event));
      }
      return tr;
    }))));
}

const MARKS = {
  // requests
  pending: ["request", "pending"], reserved: ["request", "reserved"], resolved: ["done", "resolved"],
  retracted: ["idle", "retracted"], unsolicited: ["done", "unsolicited"],
  // instances and tokens
  active: ["active", "active"], completed: ["done", "completed"], canceled: ["idle", "cancelled"],
  incident: ["incident", "incident"], user_task: ["person", "waiting for a person"], request: ["request", "waiting for a result"],
  timer: ["timer", "waiting for a timer"], message: ["timer", "waiting for a message"], child: ["active", "running a called process"],
  multi_instance: ["active", "repeating"], ready: ["active", "running"], leaving: ["active", "running"],
  // tasks
  created: ["person", "open"],
};

/** A coloured shape with a word: the state of a request, instance or task. */
export function mark(state, label) {
  const [shape, word] = Object.hasOwn(MARKS, state) ? MARKS[state] : ["idle", state];
  return h("span", { class: `mark ${shape}` }, label || word);
}

/** A modal dialog around a form. `build(close)` returns the fields;
    `submit(formData)` may throw to keep the dialog open with the error. */
export function formDialog({ title, body, submitLabel = "Save", submit, large = false, danger = false }) {
  return new Promise((resolve) => {
    const error = h("div.notice.bad", { role: "alert", hidden: true });
    const confirm = h("button", { type: "submit", class: danger ? "danger" : "primary" }, submitLabel);
    const form = h("form", { method: "dialog", novalidate: false },
      h("h2", title), body, error,
      h("div.actions", h("button", { type: "button", onclick: () => dialog.close() }, "Cancel"), confirm));
    const dialog = h("dialog", { class: large ? "large" : null }, form);
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      confirm.disabled = true;
      try {
        const value = await submit(new FormData(form), form);
        dialog.dataset.done = "1";
        dialog.close();
        resolve(value === undefined ? true : value);
      } catch (failure) {
        error.textContent = failure.message;
        error.hidden = false;
      } finally {
        confirm.disabled = false;
      }
    });
    dialog.addEventListener("close", () => {
      dialog.remove();
      if (!dialog.dataset.done) resolve(null);
    });
    document.body.append(dialog);
    dialog.showModal();
  });
}

export function confirmDialog(title, text, submitLabel, danger = true) {
  return formDialog({ title, body: h("p", text), submitLabel, danger, submit: async () => true });
}

/** A question with several answers: [{label, value, class}]. Resolves to
    the value chosen, or null when cancelled. */
export function choiceDialog(title, text, choices) {
  return new Promise((resolve) => {
    let chosen = null;
    const dialog = h("dialog", h("form", { method: "dialog" },
      h("h2", title), h("p", text),
      h("div.actions", h("button", { type: "button", onclick: () => dialog.close() }, "Cancel"),
        choices.map((choice) => h("button", { type: "button", class: choice.class || null, onclick: () => { chosen = choice.value; dialog.close(); } }, choice.label)))));
    dialog.addEventListener("close", () => {
      dialog.remove();
      resolve(chosen);
    });
    document.body.append(dialog);
    dialog.showModal();
  });
}

export function field(label, control, { hint, required, error } = {}) {
  const id = control.id || `f${Math.random().toString(36).slice(2, 9)}`;
  if (control.matches && control.matches("input, select, textarea")) control.id = id;
  return h("div.field",
    h("label", { for: id, class: required ? "required" : null }, label),
    control,
    hint && h("div.hint", hint),
    h("div.error", { hidden: !error }, error || ""));
}

/** JSON as a collapsible tree. */
export function tree(value, open = 2) {
  return h("div.tree", node(null, value, open));
}

function leaf(value) {
  if (value === null) return h("span.lit", "null");
  if (typeof value === "string") return h("span.str", JSON.stringify(value));
  if (typeof value === "number") return h("span.num", String(value));
  return h("span.lit", String(value));
}

function node(key, value, open) {
  const label = key === null ? null : h("span.k", `${key}: `);
  if (value === null || typeof value !== "object") return h("div", label, leaf(value));
  const entries = Array.isArray(value) ? value.map((v, i) => [i, v]) : Object.entries(value);
  if (!entries.length) return h("div", label, Array.isArray(value) ? "[]" : "{}");
  const flat = Array.isArray(value) && value.length <= 12 && value.every((v) => v === null || typeof v !== "object");
  if (flat) return h("div", label, "[", value.flatMap((v, i) => (i ? [", ", leaf(v)] : [leaf(v)])), "]");
  const summary = Array.isArray(value) ? `${entries.length} item${entries.length === 1 ? "" : "s"}` : `${entries.length} field${entries.length === 1 ? "" : "s"}`;
  return h("details", { open: open > 0 },
    h("summary", label, h("span.muted", summary)),
    h("div.kids", entries.map(([k, v]) => node(k, v, open - 1))));
}

export function iconButton(name, label, onclick, extra = {}) {
  return h("button.icon", { type: "button", title: label, "aria-label": label, onclick, ...extra }, icon(name));
}

/** Replaces the content of `host` with the result of `load()`, showing
    failures in place. */
export async function fill(host, load) {
  try {
    mount(host, await load());
  } catch (error) {
    if (error.name !== "AbortError") mount(host, failure(error));
  }
}
