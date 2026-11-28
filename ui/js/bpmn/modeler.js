// The editing surface: place, move, connect and delete elements.

import { h, s } from "../lib/dom.js";
import { toast } from "../lib/widgets.js";
import { createCanvas } from "./viewer.js";
import { drawModel } from "./render.js";
import { KINDS, family, kindOf, newElement, newId, elementById, flowById, incoming, outgoing, reroute, extent } from "./model.js";

const GRID = 10;
const snap = (value) => Math.round(value / GRID) * GRID;

const PALETTE = [
  ["Events", ["start", "capabilityStart", "messageStart", "timer", "message", "boundaryTimer", "end", "reply", "terminate"]],
  ["Steps", ["userTask", "request", "schedule", "script", "call", "task"]],
  ["Routing", ["exclusive", "parallel"]],
];

/** Kinds an element can be turned into without losing its connections. */
export function alternatives(el) {
  const group = el.type === "startEvent" ? ["start", "capabilityStart", "messageStart"]
    : el.type === "endEvent" ? ["end", "reply", "terminate"]
    : el.type === "intermediateCatchEvent" ? ["timer", "message"]
    : family(el.type) === "gateway" ? ["exclusive", "parallel"]
    : family(el.type) === "activity" ? ["userTask", "request", "schedule", "script", "call", "task"]
    : [];
  return group;
}

/** Turns `el` into another kind, keeping id, name, position and flows. */
export function morph(el, kind) {
  const fresh = newElement(kind, 0, 0);
  const keep = { id: el.id, name: el.name, x: el.x, y: el.y, documentation: el.documentation, default: el.default };
  if (family(el.type) === "activity") Object.assign(keep, { inputs: el.inputs, outputs: el.outputs, multi: el.multi });
  for (const key of Object.keys(el)) delete el[key];
  Object.assign(el, fresh, keep);
  if (keep.documentation === undefined) delete el.documentation;
  if (keep.default === undefined) delete el.default;
  if (keep.multi === undefined) delete el.multi;
}

function paletteIcon(kind) {
  // A miniature of the symbol, drawn with the same renderer conventions.
  const spec = KINDS[kind];
  const group = family(spec.type);
  const svg = s("svg", { viewBox: "0 0 28 22", class: "pal-icon", "aria-hidden": "true" });
  if (group === "activity") {
    svg.append(s("rect", { x: 2.5, y: 2.5, width: 23, height: 17, rx: 3, class: spec.type === "callActivity" ? "thick" : null }));
    const d = { userTask: "M14 10.5a2.2 2.2 0 100-4.4 2.2 2.2 0 000 4.4zM9.8 16c0-2.4 1.9-3.8 4.2-3.8s4.2 1.4 4.2 3.8", request: "M12.3 6h3.4M12.9 6v3.4l-2.9 5a.8.8 0 00.7 1.2h6.6a.8.8 0 00.7-1.2l-2.9-5V6", schedule: "M9.5 7.5h9v8h-9zM9.5 10h9M12 6v2.5M16 6v2.5", script: "M10 7.5h8M10 11h8M10 14.5h5", call: "M10.5 7.5h7v7h-7zM14 9v4M12 11h4" }[kind];
    if (d) svg.append(s("path", { d }));
  } else if (group === "gateway") {
    svg.append(s("path", { d: "M14 2L23 11L14 20L5 11Z" }), s("path", { class: "thick", d: kind === "exclusive" ? "M11 8l6 6M17 8l-6 6" : "M14 6.5v9M9.5 11h9" }));
  } else {
    const end = spec.type === "endEvent";
    svg.append(s("circle", { cx: 14, cy: 11, r: 8, class: end ? "thick" : null }));
    if (spec.type === "intermediateCatchEvent" || spec.type === "boundaryEvent") svg.append(s("circle", { cx: 14, cy: 11, r: 5.8 }));
    if (spec.trigger === "timer") svg.append(s("path", { d: "M14 8.2V11l1.8 1.2" }));
    if (spec.trigger === "message") svg.append(s("path", { d: "M10.5 8.5h7v5h-7zM10.5 8.8L14 11.5l3.5-2.7" }));
    if (spec.trigger === "capability" || spec.trigger === "reply") svg.append(s("path", { class: spec.trigger === "reply" ? "solid" : null, d: "M12.8 7h2.4M13.2 7v2.4l-2 3.6a.6.6 0 00.5.9h4.6a.6.6 0 00.5-.9l-2-3.6V7" }));
    if (spec.trigger === "terminate") svg.append(s("circle", { cx: 14, cy: 11, r: 4, class: "solid" }));
    if (kind === "boundaryTimer") svg.append(s("path", { d: "M2 4h9M2 4v14", class: "faint" }));
  }
  return svg;
}

export function createModeler(model, { onChange = () => {}, onSelect = () => {}, onRename = () => {} } = {}) {
  const selection = new Set();
  const history = [];
  const future = [];
  let lastTag = null;
  let lastTime = 0;
  let placing = null;
  let problems = [];

  const canvas = createCanvas({
    onBackgroundDown: (event) => {
      if (placing) {
        place(event, null);
        return false;
      }
      if (selection.size) select(null);
      return true;
    },
  });
  canvas.onFit = () => canvas.fit(extent(model));
  canvas.svg.classList.add("editing");
  canvas.svg.setAttribute("aria-label", "Process diagram, editable");

  const hintLine = h("p.pal-hint.muted", "Select a symbol, then click the diagram. Click a line to insert.");
  const palette = h("aside.palette", { "aria-label": "Symbols" },
    PALETTE.map(([title, kinds]) => h("div.pal-group", h("h4", title), h("div.pal-items", kinds.map((kind) =>
      h("button", { type: "button", "data-kind": kind, title: KINDS[kind].hint, "aria-pressed": "false", onclick: () => setPlacing(placing === kind ? null : kind) },
        paletteIcon(kind), KINDS[kind].label))))),
    hintLine);
  const node = h("div.modeler", palette, h("div.modeler-canvas", canvas.svg, canvas.controls));

  function setPlacing(kind) {
    placing = kind;
    canvas.svg.classList.toggle("placing", Boolean(kind));
    for (const button of palette.querySelectorAll("button[data-kind]")) button.setAttribute("aria-pressed", String(button.dataset.kind === kind));
    hintLine.textContent = kind
      ? kind === "boundaryTimer" ? "Click the step to attach the timeout to. Esc cancels." : `Click the diagram to place: ${KINDS[kind].label}. Esc cancels.`
      : "Select a symbol, then click the diagram. Click a line to insert.";
  }

  // ---- changes and history

  const snapshot = () => JSON.stringify(model);
  function restore(text) {
    const saved = JSON.parse(text);
    for (const key of Object.keys(model)) delete model[key];
    Object.assign(model, saved);
    for (const id of [...selection]) if (!elementById(model, id) && !flowById(model, id)) selection.delete(id);
    redraw();
    onChange(model);
    onSelect(current());
  }

  /** Applies `change(model)` as one undoable step. Consecutive changes
      with the same `tag` (typing in one field) count as one step. */
  function update(change, tag = null) {
    const before = snapshot();
    change(model);
    if (snapshot() === before) return;
    const now = Date.now();
    if (!(tag && tag === lastTag && now - lastTime < 1500)) {
      history.push(before);
      if (history.length > 200) history.shift();
    }
    future.length = 0;
    lastTag = tag;
    lastTime = now;
    redraw();
    onChange(model);
  }

  function undo() {
    if (!history.length) return;
    future.push(snapshot());
    lastTag = null;
    restore(history.pop());
  }

  function redo() {
    if (!future.length) return;
    history.push(snapshot());
    lastTag = null;
    restore(future.pop());
  }

  // ---- model operations

  function attachedTo(id) {
    return model.elements.filter((e) => e.type === "boundaryEvent" && e.attachedTo === id);
  }

  function settleBoundary(el) {
    const host = elementById(model, el.attachedTo);
    if (!host) return;
    const cy = el.y + el.h / 2;
    el.x = Math.min(host.x + host.w - el.w + 6, Math.max(host.x - 6, el.x));
    el.y = (cy < host.y + host.h / 2 ? host.y : host.y + host.h) - el.h / 2;
  }

  function rerouteAround(ids) {
    for (const flow of model.flows) if (ids.has(flow.source) || ids.has(flow.target)) reroute(model, flow);
  }

  function removeElements(ids) {
    const doomed = new Set(ids);
    for (const id of ids) for (const b of attachedTo(id)) doomed.add(b.id);
    model.flows = model.flows.filter((f) => !doomed.has(f.id) && !doomed.has(f.source) && !doomed.has(f.target));
    model.elements = model.elements.filter((e) => !doomed.has(e.id));
    for (const el of model.elements) if (el.default && !flowById(model, el.default)) delete el.default;
  }

  function canConnect(source, target) {
    if (!source || !target || source.id === target.id) return "An element cannot connect to itself.";
    if (source.type === "endEvent") return "An end event has no outgoing paths.";
    if (target.type === "startEvent") return "A start event has no incoming paths.";
    if (target.type === "boundaryEvent") return "A timeout cannot have incoming paths.";
    if (model.flows.some((f) => f.source === source.id && f.target === target.id)) return "Already connected.";
    return null;
  }

  function connect(sourceId, targetId) {
    const refusal = canConnect(elementById(model, sourceId), elementById(model, targetId));
    if (refusal) {
      toast(refusal, true);
      return null;
    }
    const flow = { id: newId("Flow"), name: "", source: sourceId, target: targetId, condition: "", waypoints: [] };
    update((m) => {
      m.flows.push(flow);
      reroute(m, flow);
    });
    return flow;
  }

  function freeSpot(x, y, w, hgt) {
    const taken = (yy) => model.elements.some((e) => e.x < x + w + 10 && e.x + e.w > x - 10 && e.y < yy + hgt + 10 && e.y + e.h > yy - 10);
    let yy = y;
    for (let i = 0; i < 12 && taken(yy); i += 1) yy += 110;
    return yy;
  }

  /** Adds a new element after `sourceId`, connected to it. */
  function appendAfter(sourceId, kind) {
    const source = elementById(model, sourceId);
    if (!source) return;
    const el = newElement(kind, 0, 0);
    el.x = snap(source.x + source.w + 60);
    el.y = snap(freeSpot(el.x, source.y + source.h / 2 - el.h / 2, el.w, el.h));
    update((m) => {
      m.elements.push(el);
      const flow = { id: newId("Flow"), name: "", source: source.id, target: el.id, condition: "", waypoints: [] };
      m.flows.push(flow);
      reroute(m, flow);
    });
    select(el.id);
  }

  function place(event, target) {
    const kind = placing;
    const point = canvas.toModel(event.clientX, event.clientY);
    const shape = target && target.closest(".shape");
    const line = target && target.closest(".flow");
    if (kind === "boundaryTimer") {
      const host = shape && elementById(model, shape.dataset.id);
      if (!host || family(host.type) !== "activity") {
        toast("Attach the timeout to a step.", true);
        return;
      }
      const el = newElement(kind, point.x, host.y + host.h);
      el.attachedTo = host.id;
      update((m) => {
        m.elements.push(el);
        settleBoundary(el);
      });
      setPlacing(null);
      select(el.id);
      return;
    }
    const el = newElement(kind, snap(point.x), snap(point.y));
    const split = line && flowById(model, line.dataset.id);
    const fits = split && KINDS[kind].type !== "startEvent" && KINDS[kind].type !== "endEvent";
    update((m) => {
      m.elements.push(el);
      if (fits) {
        // Dropped on a line: put the element in between.
        const second = { id: newId("Flow"), name: "", source: el.id, target: split.target, condition: "", waypoints: [] };
        split.target = el.id;
        m.flows.push(second);
        reroute(m, split);
        reroute(m, second);
      }
    });
    setPlacing(null);
    select(el.id);
  }

  // ---- selection and drawing

  function current() {
    if (selection.size !== 1) return null;
    const [id] = selection;
    return elementById(model, id) || flowById(model, id);
  }

  function select(id, additive = false) {
    if (!additive) selection.clear();
    if (id) {
      if (additive && selection.has(id)) selection.delete(id);
      else selection.add(id);
    }
    decorate();
    onSelect(current());
  }

  const PAD = [
    ["userTask", "User task", "M0 -1.5a2.6 2.6 0 100-5.2 2.6 2.6 0 000 5.2zM-5 6c0-3 2.2-4.8 5-4.8S5 3 5 6"],
    ["request", "Capability request", "M-2 -6h4M-1.2 -6v4.2L-4.8 4.6a1 1 0 00.9 1.4h7.8a1 1 0 00.9-1.4L1.2 -1.8V-6"],
    ["exclusive", "Decision", "M0 -7L7 0L0 7L-7 0Z"],
    ["end", "End", "M0 -6a6 6 0 100 12 6 6 0 000-12z"],
    ["connect", "Connect (drag)", "M-6 5L5 -6M5 -6h-5.5M5 -6v5.5"],
    ["delete", "Delete", "M-5 -5l10 10M5 -5l-10 10"],
  ];

  function decorate() {
    for (const node of canvas.content.querySelectorAll(".selected")) node.classList.remove("selected");
    for (const id of selection) {
      const node = canvas.content.querySelector(`[data-id="${CSS.escape(id)}"]`);
      if (node) node.classList.add("selected");
    }
    canvas.tools.replaceChildren();
    // Problems reported by the server, as marks on the elements.
    for (const problem of problems) {
      const el = problem.element && elementById(model, problem.element);
      if (!el) continue;
      canvas.tools.append(s("path", { class: `problem ${problem.severity}`, d: "M0 -7L7 6H-7Z", transform: `translate(${el.x + 2} ${el.y + 1})` },
        s("title", problem.message)));
    }
    const el = current();
    if (!el || !("w" in el)) return;
    const actions = PAD.filter(([action]) => {
      if (action === "delete") return true;
      if (el.type === "endEvent") return false;
      return true;
    });
    const pad = s("g", { class: "pad", transform: `translate(${el.x + el.w + 12} ${el.y + (family(el.type) === "activity" ? 2 : -6)})` });
    actions.forEach(([action, title, d], i) => {
      const col = i % 2;
      const row = Math.floor(i / 2);
      pad.append(s("g", { class: `pad-btn ${action}`, "data-action": action, transform: `translate(${col * 26 + 11} ${row * 26 + 11})`, role: "button", tabindex: "0", "aria-label": title },
        s("title", title), s("rect", { x: -11, y: -11, width: 22, height: 22, rx: 3 }), s("path", { d, class: action === "end" ? "thick" : null })));
    });
    canvas.tools.append(pad);
  }

  function redraw() {
    drawModel(model, canvas.content);
    decorate();
  }

  // ---- pointer interaction

  canvas.svg.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    const padButton = event.target.closest(".pad-btn");
    if (padButton) {
      event.preventDefault();
      padAction(padButton.dataset.action, event);
      return;
    }
    const shape = event.target.closest(".shape");
    const line = event.target.closest(".flow");
    if (placing) {
      if (shape || line) place(event, event.target);
      return;
    }
    if (line && !shape) {
      select(line.dataset.id);
      return;
    }
    if (!shape) return;
    const id = shape.dataset.id;
    if (event.shiftKey) {
      select(id, true);
      return;
    }
    if (!selection.has(id)) select(id);
    startDrag(event);
  });

  canvas.svg.addEventListener("dblclick", (event) => {
    if (event.target.closest(".shape, .flow")) onRename();
  });

  function startDrag(event) {
    const origin = canvas.toModel(event.clientX, event.clientY);
    const moving = new Map();
    for (const id of selection) {
      const el = elementById(model, id);
      if (!el) continue;
      moving.set(el.id, { x: el.x, y: el.y });
      for (const b of attachedTo(el.id)) moving.set(b.id, { x: b.x, y: b.y });
    }
    if (!moving.size) return;
    const before = snapshot();
    let moved = false;
    try { canvas.svg.setPointerCapture(event.pointerId); } catch { /* a synthetic event has no pointer to capture */ }
    const move = (e) => {
      const now = canvas.toModel(e.clientX, e.clientY);
      const dx = snap(now.x - origin.x);
      const dy = snap(now.y - origin.y);
      if (!moved && Math.abs(now.x - origin.x) + Math.abs(now.y - origin.y) < 4) return;
      moved = true;
      for (const [id, start] of moving) {
        const el = elementById(model, id);
        el.x = start.x + dx;
        el.y = start.y + dy;
      }
      for (const [id] of moving) {
        const el = elementById(model, id);
        if (el.type === "boundaryEvent" && !moving.has(el.attachedTo)) settleBoundary(el);
      }
      rerouteAround(new Set(moving.keys()));
      redraw();
    };
    const up = () => {
      canvas.svg.removeEventListener("pointermove", move);
      canvas.svg.removeEventListener("pointerup", up);
      canvas.svg.removeEventListener("pointercancel", up);
      if (moved && snapshot() !== before) {
        history.push(before);
        future.length = 0;
        lastTag = null;
        onChange(model);
      }
    };
    canvas.svg.addEventListener("pointermove", move);
    canvas.svg.addEventListener("pointerup", up);
    canvas.svg.addEventListener("pointercancel", up);
  }

  function padAction(action, event) {
    const el = current();
    if (!el) return;
    if (action === "delete") return removeSelection();
    if (action !== "connect") return appendAfter(el.id, action);
    // Drag a line from the element to its target.
    const start = { x: el.x + el.w / 2, y: el.y + el.h / 2 };
    const rubber = s("path", { class: "rubber" });
    canvas.tools.append(rubber);
    try { canvas.svg.setPointerCapture(event.pointerId); } catch { /* a synthetic event has no pointer to capture */ }
    const move = (e) => {
      const p = canvas.toModel(e.clientX, e.clientY);
      rubber.setAttribute("d", `M${start.x} ${start.y}L${p.x} ${p.y}`);
    };
    const up = (e) => {
      canvas.svg.removeEventListener("pointermove", move);
      canvas.svg.removeEventListener("pointerup", up);
      rubber.remove();
      try { canvas.svg.releasePointerCapture(e.pointerId); } catch { /* nothing was captured */ }
      const under = document.elementFromPoint(e.clientX, e.clientY);
      const shape = under && under.closest(".shape");
      if (shape && shape.dataset.id !== el.id) {
        const flow = connect(el.id, shape.dataset.id);
        if (flow) select(flow.id);
      }
    };
    canvas.svg.addEventListener("pointermove", move);
    canvas.svg.addEventListener("pointerup", up);
  }

  function removeSelection() {
    if (!selection.size) return;
    const ids = [...selection];
    update((m) => {
      m.flows = m.flows.filter((f) => !ids.includes(f.id));
      removeElements(ids.filter((id) => elementById(m, id)));
      for (const el of m.elements) if (el.default && !flowById(m, el.default)) delete el.default;
    });
    select(null);
  }

  canvas.svg.addEventListener("keydown", (event) => {
    const mod = event.ctrlKey || event.metaKey;
    if (event.key === "Escape") {
      if (placing) setPlacing(null);
      else select(null);
    } else if (event.key === "Delete" || event.key === "Backspace") {
      event.preventDefault();
      removeSelection();
    } else if (mod && event.key.toLowerCase() === "z") {
      event.preventDefault();
      if (event.shiftKey) redo();
      else undo();
    } else if (mod && event.key.toLowerCase() === "y") {
      event.preventDefault();
      redo();
    } else if (event.key.startsWith("Arrow") && selection.size) {
      event.preventDefault();
      const step = event.altKey ? 1 : GRID;
      const [dx, dy] = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, -step], ArrowDown: [0, step] }[event.key];
      update((m) => {
        const moved = new Set();
        for (const id of selection) {
          const el = elementById(m, id);
          if (!el) continue;
          for (const part of [el, ...attachedTo(el.id)]) {
            if (moved.has(part.id)) continue;
            part.x += dx;
            part.y += dy;
            moved.add(part.id);
          }
          if (el.type === "boundaryEvent") settleBoundary(el);
        }
        rerouteAround(moved);
      }, "nudge");
    } else if (event.key === "Enter" && event.target.closest && event.target.closest(".pad-btn")) {
      padAction(event.target.closest(".pad-btn").dataset.action, event);
    }
  });

  redraw();
  const observer = new ResizeObserver(() => {
    if (canvas.svg.getBoundingClientRect().width) {
      canvas.fit(extent(model), 1);
      observer.disconnect();
    }
  });
  observer.observe(canvas.svg);

  return {
    node, model, canvas, update, undo, redo, select, connect, removeSelection, redraw,
    selected: current,
    canUndo: () => history.length > 0,
    canRedo: () => future.length > 0,
    incoming: (id) => incoming(model, id),
    outgoing: (id) => outgoing(model, id),
    setProblems(list) {
      problems = list || [];
      decorate();
    },
    kindOf,
  };
}
