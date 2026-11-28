// An editable form generated from a JSON Schema: this is how a request's
// parameters or a result's data are entered, with the structure the
// capability prescribes.

import { h, icon } from "../lib/dom.js";
import { optionalOf, fields, blank, typeLabel } from "./schema.js";

/** "FormulationComponent" reads better as "formulation component". */
const itemName = (type) => (type === "object" ? "item" : type.replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase());
const nice = (name) => name.replace(/_/g, " ").replace(/^./, (c) => c.toUpperCase());

/**
 * Builds a form for `schema` holding `value`.
 * Returns { node, value() } where value() reads the current JSON; empty
 * optional fields are left out.
 */
export function schemaForm(schema, value, { onChange = () => {} } = {}) {
  const root = schema;
  const state = { value: value === undefined ? blank(schema, root) : structuredClone(value) };
  const node = h("div.schemaform");
  const render = () => node.replaceChildren(editor(schema, state.value, (next) => { state.value = next; onChange(); }, 0, true));

  function scalar(s, current, set) {
    if (s.enum) {
      return h("select", { onchange: (e) => set(JSON.parse(e.target.value)) },
        s.enum.map((option) => h("option", { value: JSON.stringify(option), selected: option === current }, String(option))));
    }
    if (s.type === "boolean") {
      return h("input", { type: "checkbox", checked: current === true, onchange: (e) => set(e.target.checked) });
    }
    if (s.type === "number" || s.type === "integer") {
      return h("input", {
        type: "number", step: s.type === "integer" ? "1" : "any", value: current ?? "",
        oninput: (e) => set(e.target.value === "" ? undefined : Number(e.target.value)),
      });
    }
    return h("input", { type: "text", value: current ?? "", oninput: (e) => set(e.target.value === "" ? undefined : e.target.value) });
  }

  function editor(rawSchema, current, set, depth, isRoot = false) {
    const [s] = optionalOf(rawSchema, root);
    if (s.type === "object" && s.properties) {
      const object = current && typeof current === "object" && !Array.isArray(current) ? current : {};
      if (object !== current) set(object);
      const rows = fields(s, root).map((field) => {
        const child = field.schema;
        const setField = (next) => {
          if (next === undefined) delete object[field.name];
          else object[field.name] = next;
          set(object);
        };
        const nested = (child.type === "object" && child.properties) || child.type === "array";
        const present = object[field.name] !== undefined && object[field.name] !== null;
        const label = h("span", { class: field.required ? "required" : null }, nice(field.name));
        const meta = h("span.muted.small", [field.unit && field.unit, field.type].filter(Boolean).join(", "));
        if (nested) {
          // Optional structures start collapsed and absent.
          const body = h("div.sf-nested");
          const fillBody = () => body.replaceChildren(editor(child, object[field.name], setField, depth + 1));
          const details = h("details.sf-group", { open: field.required || present },
            h("summary", label, " ", meta), field.description && h("p.hint.muted.small", field.description), body);
          if (field.required || present) {
            if (!present) object[field.name] = blank(child, root);
            fillBody();
          } else {
            const add = h("button.quiet", { type: "button", onclick: () => { setField(blank(child, root)); fillBody(); } }, icon("plus"), `Add ${nice(field.name).toLowerCase()}`);
            body.append(add);
          }
          return details;
        }
        const control = scalar(child, object[field.name], setField);
        if (child.type === "boolean") return h("label.choice", control, h("span", label, " ", field.description && h("span.muted.small", field.description)));
        return h("label.sf-row", h("span.sf-label", label, " ", meta), control, field.description && h("span.hint.muted.small", field.description));
      });
      return h(isRoot ? "div.sf-object.root" : "div.sf-object", rows);
    }
    if (s.type === "array" && !Array.isArray(s.prefixItems)) {
      const list = Array.isArray(current) ? current : [];
      const [item] = optionalOf(s.items || {}, root);
      const host = h("div.sf-list");
      const draw = () => {
        host.replaceChildren(
          ...list.map((entry, index) => {
            const setItem = (next) => { list[index] = next; set(list); };
            const remove = h("button.icon.quiet", { type: "button", title: "Remove", "aria-label": `Remove item ${index + 1}`, onclick: () => { list.splice(index, 1); set(list); draw(); } }, icon("x"));
            return h("div.sf-item", h("div.sf-item-body", editor(item, entry, setItem, depth + 1)), remove);
          }),
          h("button.quiet", { type: "button", onclick: () => { list.push(blank(item, root) ?? (item.type === "number" || item.type === "integer" ? 0 : "")); set(list); draw(); } },
            icon("plus"), `Add ${itemName(typeLabel(item, root))}`));
      };
      draw();
      if (current !== list) set(list);
      return host;
    }
    if (s.type === "string" || s.type === "number" || s.type === "integer" || s.type === "boolean" || s.enum) {
      return scalar(s, current, (next) => set(next));
    }
    // Anything else (maps, tuples, unions): edit as JSON.
    const area = h("textarea.code", { rows: 3, value: current === undefined || current === null ? "" : JSON.stringify(current, null, 2) });
    area.addEventListener("input", () => {
      try {
        set(area.value.trim() === "" ? undefined : JSON.parse(area.value));
        area.removeAttribute("aria-invalid");
      } catch {
        area.setAttribute("aria-invalid", "true");
      }
    });
    return area;
  }

  render();
  return {
    node,
    value: () => prune(state.value),
    set(next) {
      state.value = structuredClone(next);
      render();
    },
  };
}

/** Drops undefined and empty optional entries left behind by editing. */
function prune(value) {
  if (Array.isArray(value)) return value.map(prune);
  if (value && typeof value === "object") {
    const out = {};
    for (const [key, entry] of Object.entries(value)) if (entry !== undefined) out[key] = prune(entry);
    return out;
  }
  return value;
}
