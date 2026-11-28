// Forms and the form builder. A form is stored in the form-js JSON format
// that Camunda's tools read and write.

import { h, mount, icon } from "../lib/dom.js";
import { get, put, post, del } from "../lib/api.js";
import { pageHead, table, toast, formDialog, field, act, iconButton, confirmDialog, empty } from "../lib/widgets.js";
import { ago, download } from "../lib/format.js";
import { renderForm } from "../forms/render.js";

const TYPES = [
  ["textfield", "Text"], ["textarea", "Text area"], ["number", "Number"], ["checkbox", "Checkbox"],
  ["radio", "Radio group"], ["select", "Dropdown"], ["checklist", "Checkbox group"], ["datetime", "Date / time"],
  ["filepicker", "File upload"], ["valuelist", "Value list"], ["json", "Structured value (JSON)"],
  ["text", "Text block"], ["separator", "Divider"], ["group", "Group"], ["dynamiclist", "Dynamic list"],
];
const LABEL = Object.fromEntries(TYPES);
const WITH_OPTIONS = ["radio", "select", "checklist", "taglist"];
const CONTAINERS = ["group", "dynamiclist"];
const NO_KEY = ["text", "separator", "spacer", "group", "dynamiclist", "html", "image", "button"];

const slug = (text) => text.trim().replace(/[^A-Za-z0-9]+(.)?/g, (_, c) => (c ? c.toUpperCase() : "")).replace(/^[A-Z]/, (c) => c.toLowerCase()) || "field";

async function newForm(ctx, existing) {
  const name = h("input", { type: "text", required: true, placeholder: "Order approval" });
  const id = h("input", { type: "text", required: true, class: "mono", pattern: "[A-Za-z0-9_.\\-]+", placeholder: "order-approval" });
  let touched = false;
  id.addEventListener("input", () => { touched = true; });
  name.addEventListener("input", () => { if (!touched) id.value = name.value.trim().toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, ""); });
  const created = await formDialog({
    title: "New form", submitLabel: "Create",
    body: h("div.stack-s", field("Name", name), field("Form ID", id, { hint: "Processes reference the form by this ID." })),
    submit: async () => {
      if (existing.includes(id.value)) throw new Error("A form with this ID already exists.");
      return put(`/api/v1/forms/${encodeURIComponent(id.value)}`, { name: name.value.trim(), schema: { type: "default", id: id.value, components: [] } });
    },
  });
  if (created) ctx.go(`#/forms/${encodeURIComponent(created.id)}`);
}

/**
 * Makes forms from a tenant's spec: for each capability it offers, a form
 * to ask it (narrowed to its limitations) and a form for the result.
 * `preset` may name the tenant (uuid) and the form (quantity, method,
 * purpose) to start with. Resolves to the stored form, or null.
 */
export async function formsFromSpec({ preset = {} } = {}) {
  const [tenants, stored] = await Promise.all([get("/api/v1/tenants"), get("/api/v1/forms")]);
  const offering = tenants.filter((t) => (t.limitations || []).length);
  const existing = new Set(stored.map((f) => f.id));
  const PASTED = "(pasted)";
  const source = h("select",
    offering.map((t) => h("option", { value: t.uuid, selected: t.uuid === preset.tenant }, t.name)),
    h("option", { value: PASTED }, "Paste a spec"));
  const pasted = h("textarea.code", { rows: 6, spellcheck: "false", placeholder: '{"name": "Densimeter", "limitations": [{"quantity": "density", "method": "vibrating_tube_densimetry", "limitations": [{"temperature": [{"min": 288.15, "max": 318.15}]}]}]}' });
  const pastedField = field("Tenant spec", pasted, { hint: "JSON with name and limitations, as for registration." });
  const which = h("select");
  const id = h("input", { type: "text", required: true, class: "mono", pattern: "[A-Za-z0-9_.\\-]+", maxlength: "80" });
  const idField = field("Form ID", id, { hint: "Processes and tenants reference the form by this ID." });
  const about = h("div.stack-s");
  const preview = h("div.specforms-preview");
  let made = [];
  const current = () => made[Number(which.value)] || null;

  const show = () => {
    const form = current();
    if (!form) {
      mount(preview, h("p.muted", "No form."));
      mount(about);
      id.value = "";
      return;
    }
    id.value = form.id;
    mount(about,
      h("p.muted.small", form.purpose === "request"
        ? "Inputs are restricted to the tenant's limitations."
        : "Fields follow the capability's result schema."),
      form.notes.length ? h("ul.muted.small", form.notes.map((note) => h("li", note))) : null);
    mount(preview, renderForm(form.schema, { evaluate: { form: form.schema }, preview: true }).node);
    warn();
  };
  const warn = () => {
    const slot = idField.querySelector(".hint");
    slot.textContent = existing.has(id.value.trim()) ? "This ID exists. Saving creates a new revision and overwrites manual changes." : "Processes and tenants reference the form by this ID.";
  };
  id.addEventListener("input", warn);

  const load = async () => {
    pastedField.hidden = source.value !== PASTED;
    let answer = { forms: [], unknown: [] };
    let problem = null;
    try {
      if (source.value !== PASTED) answer = await post("/api/v1/forms/generate", { tenant_uuid: source.value });
      else if (pasted.value.trim()) {
        let spec;
        try {
          spec = JSON.parse(pasted.value);
        } catch {
          throw new Error("Invalid JSON.");
        }
        answer = await post("/api/v1/forms/generate", { tenant: spec });
      }
    } catch (error) {
      problem = error.message;
    }
    made = answer.forms;
    const wanted = (f) => f.quantity === preset.quantity && f.method === preset.method && f.purpose === preset.purpose;
    which.replaceChildren(...made.map((f, i) => h("option", { value: String(i), selected: wanted(f) }, `${f.quantity} / ${f.method}: ${f.purpose === "request" ? "request form" : "result form"}`)));
    show();
    if (problem) mount(about, h("p.notice.bad", problem));
    else if (answer.unknown.length) about.append(h("p.notice", `No capability registered for ${answer.unknown.join(", ")}.`));
  };
  source.addEventListener("change", load);
  pasted.addEventListener("change", load);
  which.addEventListener("change", show);
  if (!offering.length) source.value = PASTED;
  await load();

  return formDialog({
    title: "Generate forms", large: true, submitLabel: "Save",
    body: h("div.stack-s",
      h("p.muted", "Generates request and result forms from a tenant's capabilities and limitations."),
      h("div.halves", field("Tenant", source), field("Form", which)),
      pastedField, about, preview, idField),
    submit: async () => {
      const form = current();
      if (!form) throw new Error("No form to save.");
      const key = id.value.trim();
      return put(`/api/v1/forms/${encodeURIComponent(key)}`, { name: form.name, schema: { ...form.schema, id: key } });
    },
  });
}

export async function formList(ctx) {
  ctx.title("Forms");
  const host = h("div");
  const load = async () => {
    const rows = await get("/api/v1/forms");
    const create = () => newForm(ctx, rows.map((r) => r.id));
    mount(host,
      pageHead("Forms", "Forms for starting processes and completing tasks.", [
        h("button", { type: "button", onclick: async () => { const saved = await formsFromSpec(); if (saved) ctx.go(`#/forms/${encodeURIComponent(saved.id)}`); } }, "Generate from tenant"),
        h("button.primary", { type: "button", onclick: create }, icon("plus"), "New form")]),
      rows.length ? table([
        { label: "Form", cell: (f) => [h("a", { href: `#/forms/${encodeURIComponent(f.id)}` }, f.name), h("span.sub.mono", f.id)] },
        { label: "Fields", class: "num", cell: (f) => String(f.fields) },
        { label: "Revision", class: "num", cell: (f) => String(f.version) },
        { label: "Updated", cell: (f) => h("span.when", ago(f.updated_at), f.updated_by ? ` by ${f.updated_by}` : "") },
      ], rows, { onRow: (f) => ctx.go(`#/forms/${encodeURIComponent(f.id)}`) })
        : empty("No forms yet", "Forms collect input for process starts and tasks.", h("button.primary", { type: "button", onclick: create }, "New form")));
  };
  await load();
  ctx.onChanges((topics) => {
    if (!topics || topics.includes("forms")) load().catch(() => {});
  });
  return host;
}

function fresh(type, taken) {
  const component = { type };
  if (type === "text") return { ...component, text: "Enter instructions here." };
  if (type === "separator") return component;
  const label = LABEL[type];
  component.label = label;
  if (CONTAINERS.includes(type)) return { ...component, path: uniqueKey(type === "group" ? "details" : "rows", taken), components: [] };
  component.key = uniqueKey(slug(label), taken);
  if (WITH_OPTIONS.includes(type)) component.values = [{ label: "Option 1", value: "first" }, { label: "Option 2", value: "second" }];
  if (type === "datetime") component.subtype = "date";
  if (type === "valuelist") component.itemType = "number";
  return component;
}

function uniqueKey(base, taken) {
  let key = base;
  for (let n = 2; taken.has(key); n += 1) key = `${base}${n}`;
  return key;
}

function allKeys(components, into = new Set()) {
  for (const c of components || []) {
    if (c.key) into.add(c.key);
    if (c.path) into.add(c.path);
    allKeys(c.components, into);
  }
  return into;
}

export async function formBuilder(ctx, id) {
  const stored = await get(`/api/v1/forms/${encodeURIComponent(id)}`);
  ctx.title(stored.name);
  const form = structuredClone(stored.schema);
  form.components = form.components || [];
  let name = stored.name;
  let selected = null; // path of indices
  let dirty = false;
  const status = h("span.muted.small", { role: "status" }, `Revision ${stored.version}, saved ${ago(stored.updated_at)}.`);
  const structure = h("div.fb-structure");
  const properties = h("aside.fb-props");
  const preview = h("div.fb-preview");
  const sample = h("pre.block.small");

  const locate = (path) => {
    let list = form.components;
    for (const index of path.slice(0, -1)) list = list[index].components;
    return { list, index: path[path.length - 1], component: list[path[path.length - 1]] };
  };
  const same = (a, b) => a && b && a.length === b.length && a.every((v, i) => v === b[i]);

  function changed(redrawStructure = true) {
    dirty = true;
    status.textContent = "Unsaved changes.";
    if (redrawStructure) drawStructure();
    drawPreview();
  }

  function drawPreview() {
    const rendered = renderForm(form, { evaluate: { form }, preview: true, onChange: (values) => { sample.textContent = JSON.stringify(values, null, 2); } });
    sample.textContent = JSON.stringify(rendered.data(), null, 2);
    mount(preview, rendered.node);
  }

  function add(type) {
    const component = fresh(type, allKeys(form.components));
    let target = form.components;
    let at = target.length;
    let path = [at];
    if (selected) {
      const here = locate(selected);
      if (CONTAINERS.includes(here.component.type)) {
        target = here.component.components = here.component.components || [];
        at = target.length;
        path = [...selected, at];
      } else {
        target = here.list;
        at = here.index + 1;
        path = [...selected.slice(0, -1), at];
      }
    }
    target.splice(at, 0, component);
    selected = path;
    changed();
    drawProperties();
  }

  function row(component, path) {
    const title = component.type === "text" ? (component.text || "").split("\n")[0].replace(/\*\*|`/g, "").slice(0, 60) : component.label || LABEL[component.type] || component.type;
    const { list, index } = locate(path);
    const move = (delta) => {
      const [item] = list.splice(index, 1);
      list.splice(index + delta, 0, item);
      selected = [...path.slice(0, -1), index + delta];
      changed();
    };
    const button = h("button.fb-row", { type: "button", "aria-pressed": String(same(selected, path)), onclick: () => { selected = path; drawStructure(); drawProperties(); } },
      h("span.fb-title", title, component.validate && component.validate.required ? h("span.error", " *") : null),
      h("span.fb-meta", LABEL[component.type] || component.type, component.key ? h("code", ` ${component.key}`) : component.path ? h("code", ` ${component.path}`) : null,
        component.conditional && component.conditional.hide ? " (conditional)" : null));
    const item = h("li", h("div.fb-line", button,
      iconButton("up", "Move up", () => move(-1), { disabled: index === 0, class: "icon quiet" }),
      iconButton("down", "Move down", () => move(1), { disabled: index === list.length - 1, class: "icon quiet" })));
    if (CONTAINERS.includes(component.type)) {
      item.append(h("ul.fb-list.nested", (component.components || []).map((child, i) => row(child, [...path, i])),
        !(component.components || []).length ? h("li.muted.small", "Empty. Select the group to add fields.") : null));
    }
    return item;
  }

  function drawStructure() {
    mount(structure,
      form.components.length ? h("ul.fb-list", form.components.map((component, i) => row(component, [i])))
        : h("p.empty", h("strong", "No fields"), "Add a field from the list on the left."));
  }

  function drawProperties() {
    if (!selected) {
      const nameInput = h("input", { type: "text", value: name });
      nameInput.addEventListener("input", () => { name = nameInput.value; dirty = true; status.textContent = "Unsaved changes."; });
      mount(properties, h("h2", "Form"), field("Name", nameInput), h("dl.facts", h("dt", "Form ID"), h("dd.mono", id)),
        stored.used_by.length ? h("div", h("h4", "Used by"), h("ul", stored.used_by.map((p) => h("li", h("a", { href: `#/processes/${encodeURIComponent(p.process_id)}` }, p.name || p.process_id)))))
          : h("p.muted.small", "Not used by any deployed process."),
        h("p.muted.small", "Select a field to edit it."));
      return;
    }
    const { list, index, component: c } = locate(selected);
    const bind = (label, get, set, options = {}) => {
      const control = options.area ? h("textarea", { rows: options.rows || 3, value: get() ?? "", class: options.mono ? "code" : null }) : h("input", { type: options.type || "text", value: get() ?? "", class: options.mono ? "mono" : null, placeholder: options.placeholder || null });
      control.addEventListener("input", () => { set(control.value); changed(options.structural !== false); });
      return field(label, control, { hint: options.hint });
    };
    const numberOrNothing = (text) => (text === "" ? undefined : Number(text));
    const validate = () => (c.validate = c.validate || {});
    const setOr = (object, key, value) => { if (value === undefined || value === "" || value === false) delete object[key]; else object[key] = value; };
    const parts = [h("div.props-head", h("h2", LABEL[c.type] || c.type))];

    if (c.type === "text") {
      parts.push(bind("Text", () => c.text, (v) => { c.text = v; }, { area: true, rows: 6, hint: "Blank lines separate paragraphs. Supports **bold** and `code`." }));
    } else if (c.type !== "separator") {
      parts.push(bind("Label", () => c.label, (v) => { c.label = v; }));
      if (CONTAINERS.includes(c.type)) {
        parts.push(bind(c.type === "group" ? "Variable" : "List variable", () => c.path, (v) => setOr(c, "path", v.trim()), { mono: true, hint: c.type === "group" ? "Optional. Nests the group's fields under this variable." : "Receives one entry per row." }));
      } else {
        parts.push(bind("Variable", () => c.key, (v) => { c.key = v.trim(); }, { mono: true, hint: "Process variable. Dots nest: order.amount." }));
        parts.push(bind("Help text", () => c.description, (v) => setOr(c, "description", v), { structural: false }));
        const required = h("input", { type: "checkbox", checked: Boolean(c.validate && c.validate.required) });
        required.addEventListener("change", () => { setOr(validate(), "required", required.checked); changed(); });
        parts.push(h("label.choice", required, c.type === "checkbox" ? "Must be ticked" : "Required"));
      }
    }
    if (c.type === "textfield" || c.type === "textarea") {
      parts.push(h("div.halves.tight",
        bind("Min length", () => c.validate && c.validate.minLength, (v) => setOr(validate(), "minLength", numberOrNothing(v)), { type: "number", structural: false }),
        bind("Max length", () => c.validate && c.validate.maxLength, (v) => setOr(validate(), "maxLength", numberOrNothing(v)), { type: "number", structural: false })));
      if (c.type === "textfield") parts.push(bind("Pattern", () => c.validate && c.validate.pattern, (v) => setOr(validate(), "pattern", v), { mono: true, placeholder: "^[A-Z]{2}-\\d+$", hint: "Regular expression.", structural: false }));
    }
    if (c.type === "number") {
      const whole = h("input", { type: "checkbox", checked: c.decimalDigits === 0 });
      whole.addEventListener("change", () => { setOr(c, "decimalDigits", whole.checked ? 0 : undefined); if (!whole.checked) delete c.decimalDigits; changed(); });
      parts.push(h("div.halves.tight",
        bind("Minimum", () => c.validate && c.validate.min, (v) => setOr(validate(), "min", numberOrNothing(v)), { type: "number", structural: false }),
        bind("Maximum", () => c.validate && c.validate.max, (v) => setOr(validate(), "max", numberOrNothing(v)), { type: "number", structural: false })),
        bind("Unit", () => c.appearance && c.appearance.suffixAdorner, (v) => { c.appearance = c.appearance || {}; setOr(c.appearance, "suffixAdorner", v); }, { placeholder: "ml" }),
        h("label.choice", whole, "Whole numbers only"));
    }
    if (c.type === "valuelist") {
      const holds = h("select", [["number", "Numbers"], ["integer", "Whole numbers"], ["text", "Text"]].map(([value, label]) => h("option", { value, selected: (c.itemType || "number") === value }, label)));
      holds.addEventListener("change", () => { c.itemType = holds.value; changed(); });
      parts.push(field("Item type", holds),
        h("div.halves.tight",
          bind("Min items", () => c.validate && c.validate.minItems, (v) => setOr(validate(), "minItems", numberOrNothing(v)), { type: "number", structural: false }),
          bind("Max items", () => c.validate && c.validate.maxItems, (v) => setOr(validate(), "maxItems", numberOrNothing(v)), { type: "number", structural: false })),
        h("div.halves.tight",
          bind("Item minimum", () => c.validate && c.validate.min, (v) => setOr(validate(), "min", numberOrNothing(v)), { type: "number", structural: false }),
          bind("Item maximum", () => c.validate && c.validate.max, (v) => setOr(validate(), "max", numberOrNothing(v)), { type: "number", structural: false })),
        h("p.muted.small", "Equal min and max items give a fixed number of inputs."));
    }
    if (c.type === "json") {
      const area = h("textarea.code", { rows: 6, spellcheck: "false", value: c.schema ? JSON.stringify(c.schema, null, 2) : "" });
      area.addEventListener("input", () => {
        try {
          if (area.value.trim()) c.schema = JSON.parse(area.value);
          else delete c.schema;
          area.removeAttribute("aria-invalid");
          changed(false);
        } catch {
          area.setAttribute("aria-invalid", "true");
        }
      });
      parts.push(field("JSON Schema", area, { hint: "Optional. Leave empty to accept any JSON." }));
    }
    if (c.type === "datetime") {
      const kind = h("select", [["date", "Date"], ["time", "Time"], ["datetime", "Date and time"]].map(([value, label]) => h("option", { value, selected: (c.subtype || "date") === value }, label)));
      kind.addEventListener("change", () => { c.subtype = kind.value; changed(); });
      parts.push(field("Type", kind));
    }
    if (c.type === "filepicker") {
      const accept = h("select", [["", "Any file"], ["image/*", "Images"], ["audio/*", "Audio"], ["image/*,audio/*", "Images and audio"]].map(([value, label]) => h("option", { value, selected: (c.accept || "") === value }, label)));
      accept.addEventListener("change", () => { setOr(c, "accept", accept.value); changed(); });
      const several = h("input", { type: "checkbox", checked: c.multiple !== false });
      several.addEventListener("change", () => { if (several.checked) delete c.multiple; else c.multiple = false; changed(); });
      parts.push(field("File types", accept, { hint: "On a phone, images and audio can come from the camera or microphone." }), h("label.choice", several, "Allow multiple files"));
    }
    if (WITH_OPTIONS.includes(c.type)) {
      const host = h("div.stack-s");
      const drawOptions = () => mount(host, (c.values || []).map((option, i) => {
        const label = h("input", { type: "text", value: option.label, "aria-label": "Label", placeholder: "Label" });
        const value = h("input", { type: "text", value: option.value, class: "mono", "aria-label": "Value", placeholder: "value" });
        label.addEventListener("input", () => { option.label = label.value; changed(false); });
        value.addEventListener("input", () => { option.value = value.value; changed(false); });
        return h("div.maprow", label, h("span.muted", "="), value, iconButton("x", "Remove option", () => { c.values.splice(i, 1); drawOptions(); changed(false); }, { class: "icon quiet" }));
      }), h("button.quiet", { type: "button", onclick: () => { c.values = [...(c.values || []), { label: `Option ${(c.values || []).length + 1}`, value: `option${(c.values || []).length + 1}` }]; drawOptions(); changed(false); } }, icon("plus"), "Add option"));
      drawOptions();
      parts.push(h("fieldset", h("legend", "Options"), host));
    }
    if (c.type !== "separator") {
      parts.push(bind("Hide if", () => c.conditional && c.conditional.hide, (v) => { if (v.trim()) c.conditional = { hide: v }; else delete c.conditional; },
        { mono: true, placeholder: '= decision != "reject"', hint: "FEEL expression over form fields and process variables. Hidden fields are not stored.", structural: false }));
    }
    parts.push(h("div.actions", h("button.danger", { type: "button", onclick: () => { list.splice(index, 1); selected = null; changed(); drawProperties(); } }, icon("trash"), "Remove field")));
    mount(properties, parts);
  }

  async function save(button) {
    await act(button, async () => {
      const saved = await put(`/api/v1/forms/${encodeURIComponent(id)}`, { name: name.trim() || id, schema: form });
      dirty = false;
      status.textContent = `Revision ${saved.version}, saved just now. Applies to new tasks.`;
      toast("Form saved.");
    });
  }

  const leave = (event) => {
    if (dirty) {
      event.preventDefault();
      event.returnValue = "";
    }
  };
  window.addEventListener("beforeunload", leave);
  ctx.onLeave(() => window.removeEventListener("beforeunload", leave));

  drawStructure();
  drawProperties();
  drawPreview();
  return h("div",
    pageHead(stored.name, status, [
      h("button", { type: "button", onclick: () => download(`${id}.form`, JSON.stringify(form, null, 2), "application/json") }, icon("download"), "Export"),
      h("button.danger", { type: "button", onclick: async () => {
        if (await confirmDialog("Delete this form?", "Processes that use it cannot create tasks until it is restored.", "Delete form")) {
          try {
            await del(`/api/v1/forms/${encodeURIComponent(id)}`);
            dirty = false;
            ctx.go("#/forms");
          } catch (error) {
            toast(error.message, true);
          }
        }
      } }, "Delete"),
      h("button.primary", { type: "button", onclick: (e) => save(e.currentTarget) }, "Save form"),
    ], [h("a", { href: "#/forms" }, "Forms")]),
    h("div.formbuilder",
      h("aside.fb-palette", h("h3", "Add"), TYPES.map(([type, label]) => h("button", { type: "button", onclick: () => add(type) }, label)),
        h("button.quiet", { type: "button", onclick: () => { selected = null; drawStructure(); drawProperties(); } }, "Form settings")),
      h("div.stack",
        h("section", h("div.sectionhead", h("h2", "Fields")), structure),
        h("section", h("div.sectionhead", h("h2", "Preview"), h("span.muted.small", "Conditions apply live.")), h("div.fb-frame", preview)),
        h("section", h("details", h("summary", "Sample submission"), sample))),
      properties));
}
