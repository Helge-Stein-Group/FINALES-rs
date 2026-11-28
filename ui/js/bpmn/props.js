// The properties panel of the modeler: what the selected element does.
//
// Where an element talks to FINALES (a capability request, a provided
// capability, a posted result) the panel is driven by the capability's
// JSON Schema, so that the model is wired against the same contract the
// server enforces.

import { h, icon } from "../lib/dom.js";
import { KINDS, family, kindOf, describe, elementById, outgoing, provided } from "./model.js";
import { alternatives, morph } from "./modeler.js";
import { fields } from "../forms/schema.js";

const FEEL_HINT = "FEEL expressions start with =, e.g. = order.amount * 2. Anything else is text.";

export function createProps(modeler, registry) {
  const node = h("aside.props", { "aria-label": "Properties" });
  let nameInput = null;
  let shown = null;

  const model = () => modeler.model;

  /** A text control bound to a getter and setter on the model. */
  function text(label, get, set, { hint, placeholder, area = false, mono = false, tag } = {}) {
    const control = area
      ? h("textarea", { class: mono ? "code" : null, rows: 3, placeholder: placeholder || null, value: get() || "" })
      : h("input", { type: "text", class: mono ? "mono" : null, placeholder: placeholder || null, value: get() || "", spellcheck: mono ? "false" : null });
    control.addEventListener("input", () => modeler.update(() => set(control.value), tag || label));
    return h("label.field", h("span.label", label), control, hint && h("span.hint", hint));
  }

  function check(label, get, set, hint) {
    const control = h("input", { type: "checkbox", checked: Boolean(get()) });
    control.addEventListener("change", () => {
      modeler.update(() => set(control.checked));
      show(shown);
    });
    return h("label.choice", control, h("span", label, hint && h("span.hint.muted.small", " ", hint)));
  }

  function select(label, options, get, set, { hint, rebuild = true } = {}) {
    const control = h("select", options.map(([value, caption]) => h("option", { value, selected: value === (get() || "") }, caption)));
    control.addEventListener("change", () => {
      modeler.update(() => set(control.value));
      if (rebuild) show(shown);
    });
    return h("label.field", h("span.label", label), control, hint && h("span.hint", hint));
  }

  function section(title, ...children) {
    return h("section.props-section", title && h("h3", title), ...children);
  }

  /** A free list of mappings (source expression to target name). */
  function mappingList(el, key, { sourceLabel, targetLabel, addLabel, skip = () => false }) {
    const host = h("div.maplist");
    const draw = () => {
      const rows = (el[key] || []).map((mapping, index) => ({ mapping, index })).filter(({ mapping }) => !skip(mapping));
      host.replaceChildren(
        ...rows.map(({ mapping, index }) => {
          const source = h("input", { type: "text", class: "mono", value: mapping.source, placeholder: sourceLabel, "aria-label": sourceLabel, spellcheck: "false" });
          const target = h("input", { type: "text", class: "mono", value: mapping.target, placeholder: targetLabel, "aria-label": targetLabel, spellcheck: "false" });
          source.addEventListener("input", () => modeler.update(() => { el[key][index].source = source.value; }, `${key}${index}s`));
          target.addEventListener("input", () => modeler.update(() => { el[key][index].target = target.value; }, `${key}${index}t`));
          const remove = h("button.icon.quiet", { type: "button", title: "Remove", "aria-label": "Remove mapping", onclick: () => { modeler.update(() => el[key].splice(index, 1)); draw(); } }, icon("x"));
          return h("div.maprow", source, h("span.muted", "to"), target, remove);
        }),
        h("button.quiet", { type: "button", onclick: () => { modeler.update(() => { el[key] = [...(el[key] || []), { source: "= ", target: "" }]; }); draw(); } }, icon("plus"), addLabel));
    };
    draw();
    return host;
  }

  /** One expression per property of a schema: the wiring of a contract. */
  function schemaMapping(el, schema, intro) {
    const list = fields(schema);
    const whole = el.inputs.length === 1 && (el.inputs[0].target === "parameters" || el.inputs[0].target === "data");
    const wholeTarget = el.impl === "request" ? "parameters" : "data";
    const names = new Set(list.map((f) => f.name));
    const rows = list.map((field) => {
      const find = () => el.inputs.find((m) => m.target === field.name);
      const input = h("input", { type: "text", class: "mono", value: (find() || { source: "" }).source, placeholder: field.required ? "= expression (required)" : "= expression", spellcheck: "false", "aria-label": `Expression for ${field.name}` });
      input.addEventListener("input", () => modeler.update(() => {
        const existing = find();
        if (!input.value.trim()) el.inputs = el.inputs.filter((m) => m !== existing);
        else if (existing) existing.source = input.value;
        else el.inputs.push({ source: input.value, target: field.name });
      }, `param-${field.name}`));
      return h("div.param",
        h("div.param-name", h("span", { class: field.required ? "required" : null }, field.name), h("span.muted.small", [field.type, field.unit].filter(Boolean).join(", "))),
        input,
        field.description && h("details.param-doc", h("summary.muted.small", "Description"), h("p.small", field.description)));
    });
    return [
      intro && h("p.muted.small", intro),
      check("Single expression for the whole object", () => whole, (on) => {
        el.inputs = on ? [{ source: `= ${wholeTarget}`, target: wholeTarget }] : [];
      }),
      whole
        ? text("Expression", () => el.inputs[0].source, (v) => { el.inputs[0].source = v; }, { mono: true, hint: FEEL_HINT })
        : h("div.params", rows),
      !whole && h("details", { open: el.inputs.some((m) => !names.has(m.target.split(".")[0])) },
        h("summary.small", "More mappings (nested fields)"),
        mappingList(el, "inputs", { sourceLabel: "= expression", targetLabel: "field.path", addLabel: "Add mapping", skip: (m) => names.has(m.target) })),
    ];
  }

  function capabilityOptions() {
    return registry.capabilities.filter((c) => c.is_active);
  }

  function multiInstance(el) {
    const m = el.multi;
    return section("Repeat",
      check("Run once per list item", () => Boolean(m), (on) => {
        if (on) el.multi = { sequential: false, inputCollection: "= items", inputElement: "item", outputCollection: "", outputElement: "", completionCondition: "" };
        else delete el.multi;
      }),
      m && h("div.stack-s",
        text("List", () => m.inputCollection, (v) => { m.inputCollection = v; }, { mono: true, placeholder: "= cells" }),
        text("Item variable", () => m.inputElement, (v) => { m.inputElement = v; }, { mono: true, placeholder: "cell" }),
        check("Sequential", () => m.sequential, (on) => { m.sequential = on; }, "Otherwise in parallel."),
        text("Output list", () => m.outputCollection, (v) => { m.outputCollection = v; }, { mono: true, placeholder: "results", hint: "Variable that receives one entry per item." }),
        text("Output per item", () => m.outputElement, (v) => { m.outputElement = v; }, { mono: true, placeholder: "= result" }),
        text("Completion condition", () => m.completionCondition, (v) => { m.completionCondition = v; }, { mono: true, placeholder: "= count(results) >= 3" })));
  }

  function general(el) {
    const kinds = alternatives(el);
    nameInput = null;
    const name = text("Name", () => el.name, (v) => { el.name = v; }, { tag: "name" });
    nameInput = name.querySelector("input");
    return section(null,
      h("div.props-head", h("h2", describe(el)), h("span.id", el.id)),
      kinds.length > 1 && kindOf(el) && select("Type", kinds.map((k) => [k, KINDS[k].label]), () => kindOf(el), (kind) => morph(el, kind)),
      name);
  }

  async function forElement(el) {
    const parts = [general(el)];
    const kind = kindOf(el);
    const formOptions = [["", "No form"], ...registry.forms.map((f) => [f.id, f.name === f.id ? f.id : `${f.name} (${f.id})`])];

    if (kind === "start") {
      parts.push(section("Start form",
        select("Form", formOptions, () => el.formId, (v) => { if (v) el.formId = v; else delete el.formId; }, { rebuild: false, hint: "Its fields become process variables." })));
    }
    if (kind === "capabilityStart") {
      const options = [["", "Select a capability"], ...capabilityOptions().map((c) => [`${c.quantity}/${c.method}`, `${c.quantity} / ${c.method}`])];
      parts.push(section("Provided capability",
        select("Capability", options, () => (el.quantity ? `${el.quantity}/${el.method}` : ""), (v) => {
          const [quantity, ...rest] = v.split("/");
          Object.assign(el, { quantity: quantity || "", method: rest.join("/") });
        }),
        h("p.muted.small", "Request parameters arrive in the variable ", h("code", "parameters"), ". End with a “Post result” event.")));
    }
    if (el.trigger === "message") {
      parts.push(section("Message",
        text("Message name", () => el.messageName, (v) => { el.messageName = v; }, { mono: true, placeholder: "sample-arrived" }),
        el.type !== "startEvent" && text("Correlation key", () => el.correlationKey, (v) => { el.correlationKey = v; }, { mono: true, placeholder: "= sample.id", hint: "Must equal the correlation key of the published message." })));
    }
    if (el.trigger === "timer") {
      parts.push(section(el.type === "boundaryEvent" ? "Timeout" : "Wait",
        select("Timer type", [["duration", "Duration"], ["date", "Date and time"]], () => el.timerKind, (v) => { el.timerKind = v; }),
        text(el.timerKind === "date" ? "Date and time" : "Duration", () => el.timerValue, (v) => { el.timerValue = v; }, {
          mono: true, placeholder: el.timerKind === "date" ? "2026-12-01T09:00:00Z" : "PT30M",
          hint: el.timerKind === "date" ? "ISO 8601, or a FEEL expression such as = order.deadline." : "ISO 8601, e.g. PT30M or P2D, or a FEEL expression.",
        }),
        el.type === "boundaryEvent" && check("Interrupting", () => el.interrupting !== false, (on) => { el.interrupting = on; }, "Cancels the step on timeout. Otherwise this path runs in parallel.")));
    }
    if (kind === "userTask") {
      parts.push(section("Form and assignment",
        select("Form", formOptions, () => el.formId, (v) => { if (v) el.formId = v; else delete el.formId; }, { rebuild: false }),
        el.formId && h("p.small", h("a", { href: `#/forms/${encodeURIComponent(el.formId)}`, target: "_blank", rel: "noopener" }, "Open in form builder")),
        text("Assignee", () => el.assignee, (v) => { el.assignee = v; }, { mono: true, placeholder: "ada or = requester", hint: "User name. Leave empty to offer the task to the groups below." }),
        text("Candidate groups", () => el.candidateGroups, (v) => { el.candidateGroups = v; }, { mono: true, placeholder: "lab, purchasing" }),
        text("Candidate users", () => el.candidateUsers, (v) => { el.candidateUsers = v; }, { mono: true, placeholder: "lena, omar" }),
        text("Due date", () => el.dueDate, (v) => { el.dueDate = v; }, { mono: true, placeholder: "2026-12-01T17:00:00Z or = order.deadline" })));
    }
    if (kind === "request") {
      const quantities = [...new Set(capabilityOptions().map((c) => c.quantity))];
      const methods = capabilityOptions().filter((c) => c.quantity === el.quantity);
      const picker = section("Capability",
        select("Quantity", [["", "Select a quantity"], ...quantities.map((q) => [q, q])], () => el.quantity, (v) => {
          el.quantity = v;
          el.methods = capabilityOptions().filter((c) => c.quantity === v).slice(0, 1).map((c) => c.method);
          el.inputs = [];
        }),
        el.quantity && h("fieldset", h("legend", "Methods"), methods.map((c) => {
          const box = h("input", { type: "checkbox", checked: el.methods.includes(c.method) });
          box.addEventListener("change", () => {
            modeler.update(() => { el.methods = box.checked ? [...el.methods, c.method] : el.methods.filter((m) => m !== c.method); });
            show(shown);
          });
          return h("label.choice", box, h("span", c.method, " ", c.available ? h("span.mark.done.small", "offered") : h("span.mark.idle.small", "not offered")));
        })),
        el.quantity && h("p.muted.small", "Any tenant offering one of the methods can answer."));
      parts.push(picker);
      if (el.quantity && el.methods.length) {
        const contract = await registry.schema(el.quantity, el.methods[0]);
        if (contract) {
          parts.push(section("Parameters", ...schemaMapping(el, contract.json_schema_specifications,
            el.methods.length > 1 ? `Parameters of ${el.methods[0]}, sent for every selected method.` : "One expression per parameter.")));
        }
      }
      // Priority, budget and how the request is given out.
      const term = (key) => (el.terms || {})[key] || "";
      const setTerm = (key, value) => {
        el.terms = { ...(el.terms || {}) };
        if (String(value).trim()) el.terms[key] = String(value).trim();
        else delete el.terms[key];
      };
      const given = term("award") || (term("allocation") === "offers" ? "manual" : "");
      const byRule = given === "cheapest" || given === "earliest";
      parts.push(h("details.props-section", { open: Object.keys(el.terms || {}).length > 0 },
        h("summary", h("h3", "Priority and price")),
        text("Priority", () => term("priority"), (v) => setTerm("priority", v), { mono: true, placeholder: "normal", hint: "low, normal, high or urgent, or an expression." }),
        text("Service", () => term("qos"), (v) => setTerm("qos", v), { mono: true, placeholder: "standard", hint: "standard, critical_latency or large_files." }),
        text("Budget", () => term("budget"), (v) => setTerm("budget", v), { mono: true, placeholder: "250 or = budget", hint: "Offers above it cannot be accepted." }),
        term("budget") && text("Currency", () => term("currency"), (v) => setTerm("currency", v), { mono: true, placeholder: "EUR" }),
        select("Allocation", [["", "First to reserve"], ["cheapest", "Cheapest offer"], ["earliest", "Earliest offer"], ["manual", "Manual choice"]], () => given, (v) => {
          setTerm("award", v === "manual" ? "" : v);
          setTerm("allocation", v === "manual" ? "offers" : "");
          if (v !== "cheapest" && v !== "earliest") setTerm("offersFor", "");
        }, { hint: given ? "Tenants quote a price and a time." : "As in FINALES2." }),
        byRule && text("Collect offers for", () => term("offersFor"), (v) => setTerm("offersFor", v), { mono: true, placeholder: "PT10M", hint: "Then the best offer wins. Empty: the first acceptable offer wins." }),
        text("Needed by", () => term("neededBy"), (v) => setTerm("neededBy", v), { mono: true, placeholder: "= deadline", hint: "Shown to tenants. Informational only." })));
      parts.push(section("Result",
        text("Result variable", () => el.resultVariable, (v) => { el.resultVariable = v; }, { mono: true, placeholder: el.id, hint: "Receives the result data." }),
        h("details", { open: (el.outputs || []).length > 0 }, h("summary.small", "Output mappings"),
          h("p.muted.small", "The result is available as ", h("code", "result"), ", e.g. = mean(result.conductivity.values)."),
          mappingList(el, "outputs", { sourceLabel: "= result.field", targetLabel: "variable", addLabel: "Add output" }))));
    }
    if (kind === "schedule") {
      const value = (key) => (el.schedule || {})[key] || "";
      const put = (key) => (v) => {
        el.schedule = { ...(el.schedule || {}) };
        if (v.trim()) el.schedule[key] = v.trim();
        else delete el.schedule[key];
      };
      parts.push(section("Booking",
        provided(model()) ? h("p.muted.small", "Recorded on the request this process serves and shown to the requester. Run the step again to update it.")
          : h("p.notice.warn", "This process has no “Capability requested” start event."),
        text("Resource", () => value("resource"), put("resource"), { mono: true, placeholder: "= instrument", hint: "Instrument, room or person." }),
        text("Booked from", () => value("bookedFrom"), put("bookedFrom"), { mono: true, placeholder: "= booked_from" }),
        text("Booked until", () => value("bookedUntil"), put("bookedUntil"), { mono: true, placeholder: "= booked_until" }),
        text("Result expected", () => value("expectedAt"), put("expectedAt"), { mono: true, placeholder: "= expected_at", hint: "Date and time." }),
        text("Booking reference", () => value("bookingRef"), put("bookingRef"), { mono: true, placeholder: "= slot.reference" }),
        text("Note", () => value("note"), put("note"), { placeholder: "Detector service on Thursday" })));
    }
    if (kind === "reply") {
      const offer = provided(model());
      if (!offer) {
        parts.push(section("Result", h("p.notice.warn", "This process has no “Capability requested” start event.")));
      } else {
        const contract = await registry.schema(offer.quantity, offer.method);
        parts.push(section(`Result: ${offer.quantity} / ${offer.method}`,
          ...(contract ? schemaMapping(el, contract.json_schema_result_output, "One expression per result field.") : [h("p.notice.warn", "This capability is not registered.")])));
      }
    }
    if (kind === "script") {
      parts.push(section("Calculation",
        text("Expression", () => el.expression, (v) => { el.expression = v; }, { mono: true, area: true, placeholder: "= round half up(volume * 1.1, 2)", hint: FEEL_HINT }),
        text("Result variable", () => el.resultVariable, (v) => { el.resultVariable = v; }, { mono: true, placeholder: "plan.volume" })));
    }
    if (kind === "call") {
      const options = [["", "Select a process"], ...registry.processes.filter((p) => p.definition && p.process_id !== model().id).map((p) => [p.process_id, p.name ? `${p.name} (${p.process_id})` : p.process_id])];
      if (el.processId && !options.some(([id]) => id === el.processId)) options.push([el.processId, el.processId]);
      parts.push(section("Called process",
        select("Process", options, () => el.processId, (v) => { el.processId = v; }, { rebuild: false }),
        check("Propagate all variables to the parent", () => el.propagateAllChildVariables !== false, (on) => { if (on) delete el.propagateAllChildVariables; else el.propagateAllChildVariables = false; })));
    }
    if (kind === "exclusive") {
      const flows = outgoing(model(), el.id);
      parts.push(section("Paths",
        flows.length ? h("div.stack-s", flows.map((flow) => {
          const target = elementById(model(), flow.target);
          const isDefault = el.default === flow.id;
          const condition = h("input", { type: "text", class: "mono", value: flow.condition, disabled: isDefault, placeholder: isDefault ? "default path" : "= approved", spellcheck: "false", "aria-label": "Condition" });
          condition.addEventListener("input", () => modeler.update(() => { flow.condition = condition.value; }, `cond-${flow.id}`));
          const radio = h("input", { type: "radio", name: `default-${el.id}`, checked: isDefault });
          radio.addEventListener("change", () => { modeler.update(() => { el.default = flow.id; flow.condition = ""; }); show(shown); });
          return h("div.path", h("div.small", "to ", h("strong", (target && (target.name || describe(target))) || flow.target)), condition, h("label.choice.small", radio, "Default"));
        })) : h("p.muted.small", "Connect this decision to the following steps, then set a condition for each.")));
    }
    if (family(el.type) === "activity" && kind !== "request" && kind !== "task") {
      parts.push(section("Variables",
        h("details", { open: el.inputs.length > 0 }, h("summary.small", "Input mappings"),
          mappingList(el, "inputs", { sourceLabel: "= expression", targetLabel: "local name", addLabel: "Add input" })),
        kind !== "userTask" || true ? h("details", { open: (el.outputs || []).length > 0 }, h("summary.small", "Output mappings"),
          mappingList(el, "outputs", { sourceLabel: "= expression", targetLabel: "variable", addLabel: "Add output" })) : null));
    }
    if (family(el.type) === "activity" && kind !== "task") parts.push(multiInstance(el));
    if (!kind) parts.push(section(null, h("p.notice.warn", "This element is not supported. It is kept in the file, but the process cannot be deployed.")));
    parts.push(section(null, text("Documentation", () => el.documentation, (v) => { if (v) el.documentation = v; else delete el.documentation; }, { area: true }),
      h("button.danger", { type: "button", onclick: () => modeler.removeSelection() }, icon("trash"), "Delete")));
    return parts;
  }

  function forFlow(flow) {
    const source = elementById(model(), flow.source);
    const target = elementById(model(), flow.target);
    const decision = source && source.type === "exclusiveGateway";
    const isDefault = decision && source.default === flow.id;
    const name = text("Label", () => flow.name, (v) => { flow.name = v; }, { tag: "name" });
    nameInput = name.querySelector("input");
    return [
      section(null,
        h("div.props-head", h("h2", "Path"), h("span.id", flow.id)),
        h("p.muted.small", "From ", h("strong", (source && (source.name || describe(source))) || "?"), " to ", h("strong", (target && (target.name || describe(target))) || "?")),
        name),
      section("Condition",
        decision && check("Default path", () => isDefault, (on) => {
          if (on) { source.default = flow.id; flow.condition = ""; } else delete source.default;
        }),
        !isDefault && text("Condition", () => flow.condition, (v) => { flow.condition = v; }, { mono: true, placeholder: "= price > 100", hint: decision ? FEEL_HINT : "Outside a decision, a false condition blocks the path." })),
      section(null, h("button.danger", { type: "button", onclick: () => modeler.removeSelection() }, icon("trash"), "Delete")),
    ];
  }

  function forProcess() {
    const m = model();
    const offer = provided(m);
    const name = text("Name", () => m.name, (v) => { m.name = v; }, { tag: "name" });
    nameInput = name.querySelector("input");
    return [
      section(null,
        h("div.props-head", h("h2", "Process")),
        name,
        text("Process ID", () => m.id, (v) => { m.id = v.trim().replace(/[^A-Za-z0-9_.-]/g, "-"); }, { mono: true, hint: "Changing it creates a new process." }),
        text("Documentation", () => m.documentation, (v) => { if (v) m.documentation = v; else delete m.documentation; }, { area: true })),
      section("Role",
        offer
          ? h("p", h("span.mark.request", "Provides "), h("strong", `${offer.quantity} / ${offer.method}`), h("span.muted.small", " to all tenants."))
          : h("p.muted.small", "Started manually or through the API. Add a “Capability requested” start event to answer requests.")),
      section("Select an element", h("p.muted.small", "Click an element to edit it. Double-click to rename. Drag the arrow next to an element to connect.")),
    ];
  }

  let generation = 0;
  async function show(selection) {
    shown = selection;
    generation += 1;
    const mine = generation;
    const scroll = node.scrollTop;
    const active = document.activeElement && node.contains(document.activeElement) ? document.activeElement.getAttribute("aria-label") : null;
    let parts;
    if (!selection) parts = forProcess();
    else if ("source" in selection) parts = forFlow(selection);
    else parts = await forElement(selection);
    if (mine !== generation) return;
    node.replaceChildren(...parts.filter(Boolean));
    node.scrollTop = scroll;
    if (active) {
      const again = [...node.querySelectorAll("[aria-label]")].find((el) => el.getAttribute("aria-label") === active);
      if (again) again.focus();
    }
  }

  show(null);
  return {
    node,
    show,
    refresh: () => show(shown),
    focusName() {
      if (nameInput) {
        nameInput.focus();
        nameInput.select();
      }
    },
  };
}
