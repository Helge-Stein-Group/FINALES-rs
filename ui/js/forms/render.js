// Renders a form (form-js JSON, as Camunda's form builder writes it) with
// native controls. Conditions and validation are the server's: the form
// asks it which fields are hidden, and shows what it objects to.

import { h, icon } from "../lib/dom.js";
import { post, uploadFile } from "../lib/api.js";
import { toast } from "../lib/widgets.js";
import { toLocalInput, fromLocalInput } from "../lib/terms.js";

const DISPLAY = ["text", "html", "image", "spacer", "separator", "button", "iframe", "table", "expression"];

/** Names that reach the machinery of every object instead of a value. */
const RESERVED = new Set(["__proto__", "constructor", "prototype"]);

/** Whether a dotted path can be used as the place of a value. */
function usable(path) {
  return typeof path === "string" && path !== "" && path.split(".").every((part) => part !== "" && !RESERVED.has(part));
}

const own = (value, part) => value !== null && typeof value === "object" && Object.hasOwn(value, part);

function getPath(object, path) {
  if (!usable(path)) return undefined;
  return path.split(".").reduce((value, part) => (own(value, part) ? value[part] : undefined), object);
}

function setPath(object, path, value) {
  if (!usable(path)) return;
  const parts = path.split(".");
  let at = object;
  parts.slice(0, -1).forEach((part, i) => {
    if (!own(at, part) || at[part] === null || typeof at[part] !== "object") at[part] = /^\d+$/.test(parts[i + 1]) ? [] : Object.create(null);
    at = at[part];
  });
  const last = parts[parts.length - 1];
  if (value === undefined || value === "" || value === null) {
    if (Array.isArray(at)) at[last] = Object.create(null);
    else delete at[last];
  } else at[last] = value;
}

/** Text with **bold**, `code` and paragraphs. {{a.b}} is replaced by the
    variable of that name; nothing else is interpreted. */
function richText(source, data, keep) {
  const filled = String(source || "").replace(/\{\{\s*([\w.]+)\s*\}\}/g, (whole, path) => {
    const value = getPath(data || {}, path);
    if (value === undefined || value === null) return keep ? whole : "";
    return typeof value === "object" ? JSON.stringify(value) : String(value);
  });
  const paragraphs = filled.split(/\n{2,}/);
  return paragraphs.map((paragraph) => {
    const heading = /^(#{1,4})\s+(.*)$/.exec(paragraph.trim());
    const body = heading ? heading[2] : paragraph;
    const parts = body.split(/(\*\*[^*]+\*\*|`[^`]+`)/).map((part) => {
      if (part.startsWith("**") && part.endsWith("**")) return h("strong", part.slice(2, -2));
      if (part.startsWith("`") && part.endsWith("`")) return h("code", part.slice(1, -1));
      return part;
    });
    return heading ? h("h4", parts) : h("p", parts);
  });
}

/**
 * Options:
 *   data       initial values (process variables for a task form)
 *   evaluate   { task } | { form_id } | { form } tells the server which form
 *              to evaluate conditions for; omit to skip conditions
 *   readOnly   show values without letting them be changed
 *   preview    leave {{placeholders}} without a value visible (form builder)
 */
export function renderForm(form, { data = {}, evaluate = null, readOnly = false, preview = false, uploadTarget = { kind: "form", id: "" }, onChange = () => {} } = {}) {
  const values = Object.create(null);
  const wrappers = new Map(); // full path → field wrapper
  const hideable = []; // [name, node]
  const node = h("div.form");
  let timer = null;

  function initial(path, component) {
    const given = getPath(data, path);
    if (given !== undefined && given !== null) return given;
    return component.defaultValue;
  }

  function changed() {
    onChange(values);
    if (!evaluate) return;
    clearTimeout(timer);
    timer = setTimeout(applyConditions, 180);
  }

  async function applyConditions() {
    if (!evaluate) return;
    try {
      const answer = await post("/api/v1/forms/evaluate", { ...evaluate, data: values, context: data });
      const hidden = new Set(answer.hidden || []);
      for (const [name, wrapper] of hideable) wrapper.hidden = hidden.has(name);
    } catch {
      // Conditions are a convenience here; the server decides on submit.
    }
  }

  function wrap(component, path, control, { inlineLabel = false } = {}) {
    const required = component.validate && component.validate.required;
    const id = `fld-${Math.random().toString(36).slice(2, 9)}`;
    const target = control.matches("input, select, textarea") ? control : control.querySelector("input, select, textarea");
    if (target && !target.id) target.id = id;
    const error = h("div.error", { hidden: true });
    const label = component.label || component.dateLabel || component.key;
    const wrapper = inlineLabel
      ? h("div.field", h("label.choice", control, h("span", { class: required ? "required" : null }, label)), component.description && h("div.hint", component.description), error)
      : h("div.field",
        target && control === target ? h("label", { for: target.id, class: required ? "required" : null }, label) : h("div.label", { class: required ? "required" : null }, label),
        control, component.description && h("div.hint", component.description), error);
    wrapper.dataset.path = path;
    wrappers.set(path, wrapper);
    return wrapper;
  }

  function control(component, path) {
    const start = initial(path, component);
    const set = (value) => {
      setPath(values, path, value);
      // An objection to a field stands until the field is changed.
      const wrapper = wrappers.get(path);
      if (wrapper) {
        const slot = wrapper.querySelector(":scope > .error");
        if (slot) slot.hidden = true;
        wrapper.querySelectorAll("[aria-invalid]").forEach((el) => el.removeAttribute("aria-invalid"));
      }
      changed();
    };
    if (start !== undefined && start !== null && start !== "") setPath(values, path, start);
    const off = readOnly || component.disabled || component.readonly;
    const options = component.values || [];
    switch (component.type) {
      case "textfield":
        return wrap(component, path, h("input", { type: "text", value: start ?? "", disabled: off, oninput: (e) => set(e.target.value) }));
      case "textarea":
        return wrap(component, path, h("textarea", { rows: 4, value: start ?? "", disabled: off, oninput: (e) => set(e.target.value) }));
      case "number": {
        const whole = component.decimalDigits === 0;
        const input = h("input", { type: "number", step: whole ? "1" : "any", value: start ?? "", disabled: off, oninput: (e) => set(e.target.value === "" ? undefined : Number(e.target.value)) });
        const unit = component.appearance && (component.appearance.suffixAdorner || component.appearance.prefixAdorner);
        return wrap(component, path, unit ? h("div.inline", input, h("span.muted", unit)) : input);
      }
      case "checkbox":
        return wrap(component, path, h("input", { type: "checkbox", checked: start === true, disabled: off, onchange: (e) => set(e.target.checked) }), { inlineLabel: true });
      case "radio": {
        const name = `r-${Math.random().toString(36).slice(2, 9)}`;
        return wrap(component, path, h("div.choices", { role: "radiogroup" }, options.map((option) =>
          h("label.choice", h("input", { type: "radio", name, checked: option.value === start, disabled: off, onchange: () => set(option.value) }), option.label))));
      }
      case "select":
        return wrap(component, path, h("select", { disabled: off, onchange: (e) => set(e.target.value === "" ? undefined : options[Number(e.target.value)].value) },
          h("option", { value: "" }, "Select…"),
          options.map((option, index) => h("option", { value: String(index), selected: option.value === start }, option.label))));
      case "checklist":
      case "taglist": {
        const chosen = new Set(Array.isArray(start) ? start : []);
        return wrap(component, path, h("div.choices", options.map((option) =>
          h("label.choice", h("input", { type: "checkbox", checked: chosen.has(option.value), disabled: off, onchange: (e) => {
            if (e.target.checked) chosen.add(option.value);
            else chosen.delete(option.value);
            set(options.map((o) => o.value).filter((v) => chosen.has(v)));
          } }), option.label))));
      }
      case "datetime": {
        const type = component.subtype === "time" ? "time" : component.subtype === "datetime" ? "datetime-local" : "date";
        if (type !== "datetime-local") return wrap(component, path, h("input", { type, value: start ?? "", disabled: off, oninput: (e) => set(e.target.value) }));
        // A date and time is kept with the offset of where it was
        // entered, as form-js does, so that it means one instant.
        return wrap(component, path, h("input", { type, value: toLocalInput(start), disabled: off, oninput: (e) => set(fromLocalInput(e.target.value) || undefined) }));
      }
      case "filepicker": {
        // Files go to the server as attachments; the form keeps their ids.
        const ids = Array.isArray(start) ? [...start] : [];
        const names = new Map();
        const listed = h("ul.picked");
        const draw = () => listed.replaceChildren(...ids.map((id, i) => h("li", h("span", names.get(id) || `File ${i + 1}`),
          off ? null : h("button.quiet", { type: "button", onclick: () => { ids.splice(i, 1); set(ids.length ? [...ids] : undefined); draw(); } }, "Remove"))));
        const input = h("input", { type: "file", accept: component.accept || null, multiple: component.multiple !== false, disabled: off || preview });
        input.addEventListener("change", async () => {
          for (const file of input.files) {
            try {
              const stored = await uploadFile(file, uploadTarget);
              ids.push(stored.id);
              names.set(stored.id, stored.filename);
            } catch (error) {
              toast(`${file.name}: ${error.message}`, true);
            }
          }
          input.value = "";
          set(ids.length ? [...ids] : undefined);
          draw();
        });
        draw();
        return wrap(component, path, h("div.stack-s", input, listed));
      }
      case "valuelist": {
        // A list of numbers or texts. With as many entries at least as at
        // most it is a tuple: that many inputs, each with its name.
        const rule = component.validate || {};
        const fixed = rule.minItems && rule.minItems === rule.maxItems ? rule.minItems : 0;
        const text = component.itemType === "text" || component.itemType === "string";
        const names = component.itemLabels || [];
        const unit = component.appearance && component.appearance.suffixAdorner;
        const entries = Array.isArray(start) ? [...start] : [];
        while (entries.length < Math.max(fixed, 1)) entries.push(undefined);
        const rows = h("div.valuelist");
        const store = () => {
          const filled = entries.filter((entry) => entry !== undefined && entry !== "");
          set(filled.length ? filled : undefined);
        };
        const read = (raw) => (raw === "" ? undefined : text ? raw : Number(raw));
        const draw = () => rows.replaceChildren(...[...entries.map((entry, index) => {
          const name = names[index] || `${component.label || component.key} ${index + 1}`;
          const input = options.length
            ? h("select", { disabled: off, "aria-label": name, onchange: (e) => { entries[index] = e.target.value === "" ? undefined : options[Number(e.target.value)].value; store(); } },
              h("option", { value: "" }, "Select…"), options.map((option, i) => h("option", { value: String(i), selected: option.value === entry }, option.label)))
            : h("input", { type: text ? "text" : "number", step: text ? null : component.itemType === "integer" ? "1" : "any", value: entry ?? "", disabled: off, "aria-label": name,
              oninput: (e) => { entries[index] = read(e.target.value); store(); } });
          return h("span.valuelist-entry", names[index] && h("span.muted.small", names[index]), input,
            !fixed && !off && entries.length > 1 ? h("button.icon.quiet", { type: "button", title: "Remove", "aria-label": `Remove ${name}`, onclick: () => { entries.splice(index, 1); store(); draw(); } }, icon("x")) : null);
        }),
        unit ? h("span.muted", unit) : null,
        !fixed && !off && !(rule.maxItems && entries.length >= rule.maxItems)
          ? h("button.quiet", { type: "button", onclick: () => { entries.push(undefined); draw(); [...rows.querySelectorAll(".valuelist-entry input, .valuelist-entry select")].pop().focus(); } }, icon("plus"), "Add value") : null].filter(Boolean));
        draw();
        return wrap(component, path, rows);
      }
      case "json": {
        // Whatever has no control of its own. The server checks it against
        // the schema the field carries.
        const each = component.schema && component.schema.type === "object" && !component.schema.properties ? component.schema.additionalProperties : null;
        const kind = each && typeof each === "object" ? each.type : null;
        if (kind === "number" || kind === "integer" || kind === "string") {
          // Named values ({"Pt": 0.4, "Ni": 0.6}): a row for each.
          const pairs = start && typeof start === "object" && !Array.isArray(start) ? Object.entries(start) : [];
          if (!pairs.length) pairs.push(["", undefined]);
          const rows = h("div.stack-s");
          const store = () => {
            const filled = pairs.filter(([name, value]) => name.trim() !== "" && value !== undefined && value !== "");
            set(filled.length ? Object.fromEntries(filled.map(([name, value]) => [name.trim(), value])) : undefined);
          };
          const label = component.label || component.key;
          const draw = () => rows.replaceChildren(...pairs.map((pair, index) => h("div.maprow",
            h("input", { type: "text", value: pair[0], disabled: off, placeholder: "name", "aria-label": `${label}: name ${index + 1}`, oninput: (e) => { pair[0] = e.target.value; store(); } }),
            h("span.muted", "="),
            h("input", { type: kind === "string" ? "text" : "number", step: kind === "string" ? null : kind === "integer" ? "1" : "any", value: pair[1] ?? "", disabled: off, placeholder: "value", "aria-label": `${label}: value ${index + 1}`,
              oninput: (e) => { pair[1] = e.target.value === "" ? undefined : kind === "string" ? e.target.value : Number(e.target.value); store(); } }),
            !off && pairs.length > 1 ? h("button.icon.quiet", { type: "button", title: "Remove", "aria-label": `Remove entry ${index + 1}`, onclick: () => { pairs.splice(index, 1); store(); draw(); } }, icon("x")) : null)),
          off ? null : h("button.quiet", { type: "button", onclick: () => { pairs.push(["", undefined]); draw(); } }, icon("plus"), "Add entry"));
          draw();
          return wrap(component, path, rows);
        }
        const area = h("textarea.code", { rows: 4, value: start === undefined || start === null ? "" : JSON.stringify(start, null, 2), disabled: off, placeholder: "{ }", spellcheck: "false" });
        const invalid = h("div.error", { hidden: true }, "Invalid JSON. It will not be submitted.");
        area.addEventListener("input", () => {
          let parsed;
          let fine = true;
          try {
            parsed = area.value.trim() === "" ? undefined : JSON.parse(area.value);
          } catch {
            fine = false;
          }
          set(parsed);
          invalid.hidden = fine;
          if (!fine) area.setAttribute("aria-invalid", "true");
        });
        return wrap(component, path, h("div.stack-s", area, invalid));
      }
      default:
        return h("p.muted.small", `Unsupported field type: ${component.type}.`);
    }
  }

  function display(component) {
    switch (component.type) {
      case "text":
        return h("div.form-text", richText(component.text, data, preview));
      case "html":
        // Never interpreted as markup: forms come from whoever may edit them.
        return h("div.form-text", h("p", String(component.content || "").replace(/<[^>]+>/g, " ").trim()));
      case "separator":
        return h("hr");
      case "spacer":
        return h("div.spacer");
      default:
        return null;
    }
  }

  function build(components, prefix) {
    return (components || []).map((component) => {
      let out;
      const place = component.type === "group" ? component.path : component.type === "dynamiclist" ? component.path : DISPLAY.includes(component.type) ? undefined : component.key;
      if (place !== undefined && place !== null && place !== "" && !usable(String(place))) {
        out = h("p.muted.small", `Unsupported field name: ${place}.`);
      } else if (component.type === "group") {
        const inner = component.path ? `${prefix}${component.path}.` : prefix;
        out = h("fieldset.form-group", component.label && h("legend", component.label), component.description && h("div.hint", component.description), h("div.stack-s", build(component.components, inner)));
      } else if (component.type === "dynamiclist") {
        out = dynamicList(component, `${prefix}${component.path}`);
      } else if (DISPLAY.includes(component.type)) {
        out = display(component);
      } else if (component.key) {
        out = control(component, `${prefix}${component.key}`);
      }
      if (!out) return null;
      const name = component.id || component.key || component.path;
      if (name && component.conditional && component.conditional.hide) hideable.push([name, out]);
      return out;
    });
  }

  function dynamicList(component, path) {
    const start = getPath(data, path);
    const count = Array.isArray(start) ? start.length : component.defaultRepetitions ?? 1;
    setPath(values, path, []);
    const rows = h("div.stack-s");
    const host = h("fieldset.form-group", component.label && h("legend", component.label), component.description && h("div.hint", component.description), rows);
    const list = () => getPath(values, path);
    const draw = () => {
      rows.replaceChildren(...list().map((_, index) =>
        h("div.form-row", h("div.stack-s", build(component.components, `${path}.${index}.`)),
          !readOnly && h("button.icon.quiet", { type: "button", title: "Remove row", "aria-label": `Remove row ${index + 1}`, onclick: () => {
            // Carry the entered rows over as the new initial data.
            const kept = list().filter((__, i) => i !== index);
            setPath(data, path, structuredClone(kept));
            setPath(values, path, kept.map(() => Object.create(null)));
            draw();
            changed();
          } }, icon("x")))));
    };
    for (let i = 0; i < count; i += 1) list().push(Object.create(null));
    draw();
    if (!readOnly && component.allowAddRemove !== false) {
      host.append(h("button.quiet", { type: "button", onclick: () => {
        setPath(data, path, structuredClone(list()));
        list().push(Object.create(null));
        draw();
        changed();
      } }, icon("plus"), "Add row"));
    }
    return host;
  }

  node.append(...build(form.components || [], "").filter(Boolean));
  if (!(form.components || []).length) node.append(h("p.muted", "This form has no fields."));
  if (evaluate) applyConditions();

  return {
    node,
    data: () => structuredClone(values),
    /** Shows server-side objections: [{path, message}]. */
    setErrors(fields) {
      for (const wrapper of wrappers.values()) {
        const slot = wrapper.querySelector(":scope > .error");
        slot.hidden = true;
        wrapper.querySelectorAll("[aria-invalid]").forEach((el) => el.removeAttribute("aria-invalid"));
      }
      const loose = [];
      for (const { path, message } of fields) {
        const wrapper = wrappers.get(path);
        if (!wrapper) {
          loose.push(path ? `${path}: ${message}` : message);
          continue;
        }
        const slot = wrapper.querySelector(":scope > .error");
        slot.textContent = message.replace(/^./, (c) => c.toUpperCase());
        slot.hidden = false;
        wrapper.querySelectorAll("input, select, textarea").forEach((el) => el.setAttribute("aria-invalid", "true"));
      }
      const first = fields.map((f) => wrappers.get(f.path)).find(Boolean);
      if (first) {
        const target = first.querySelector("input, select, textarea");
        if (target) target.focus();
      }
      return loose;
    },
  };
}
