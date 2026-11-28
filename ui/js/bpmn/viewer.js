// A pan-and-zoom drawing surface, and the read-only diagram built on it:
// the model on a sheet with a legend and a title block, as on an
// engineering drawing, optionally overlaid with the state of an instance.

import { h, s } from "../lib/dom.js";
import { iconButton } from "../lib/widgets.js";
import { drawModel } from "./render.js";
import { extent, elementById } from "./model.js";

/** The bare surface: an SVG with a viewport group that pans and zooms. */
export function createCanvas({ onBackgroundDown } = {}) {
  const content = s("g", { class: "content" });
  const overlays = s("g", { class: "overlays" });
  const tools = s("g", { class: "tools" });
  const viewport = s("g", { class: "viewport" }, content, overlays, tools);
  const svg = s("svg", { class: "canvas", tabindex: "0", role: "img" }, viewport);
  const view = { x: 40, y: 40, k: 1 };

  const apply = () => viewport.setAttribute("transform", `translate(${view.x} ${view.y}) scale(${view.k})`);
  apply();

  const toModel = (clientX, clientY) => {
    const box = svg.getBoundingClientRect();
    return { x: (clientX - box.left - view.x) / view.k, y: (clientY - box.top - view.y) / view.k };
  };

  const zoomAt = (factor, clientX, clientY) => {
    const box = svg.getBoundingClientRect();
    const px = (clientX ?? box.left + box.width / 2) - box.left;
    const py = (clientY ?? box.top + box.height / 2) - box.top;
    const k = Math.min(3, Math.max(0.2, view.k * factor));
    view.x = px - ((px - view.x) / view.k) * k;
    view.y = py - ((py - view.y) / view.k) * k;
    view.k = k;
    apply();
  };

  /** Shows `box` whole, clear of `inset` (space taken at the edges). */
  const fit = (box, maxScale = 1, inset = {}) => {
    const size = svg.getBoundingClientRect();
    if (!size.width || !size.height) return;
    const pad = 32;
    const top = inset.top || 0;
    const height = size.height - top - (inset.bottom || 0);
    const k = Math.min(maxScale, (size.width - 2 * pad) / Math.max(box.w, 1), (height - 2 * pad) / Math.max(box.h, 1));
    view.k = Math.max(0.2, k);
    view.x = (size.width - box.w * view.k) / 2 - box.x * view.k;
    view.y = top + (height - box.h * view.k) / 2 - box.y * view.k;
    apply();
  };

  // Drag the background to pan.
  svg.addEventListener("pointerdown", (event) => {
    if (event.button !== 0 && event.button !== 1) return;
    if (event.button === 0 && event.target.closest(".shape, .flow, .tools")) return;
    if (onBackgroundDown && onBackgroundDown(event) === false) return;
    const start = { x: event.clientX - view.x, y: event.clientY - view.y };
    try { svg.setPointerCapture(event.pointerId); } catch { /* a synthetic event has no pointer to capture */ }
    svg.classList.add("panning");
    const move = (e) => {
      view.x = e.clientX - start.x;
      view.y = e.clientY - start.y;
      apply();
    };
    const up = () => {
      svg.classList.remove("panning");
      svg.removeEventListener("pointermove", move);
      svg.removeEventListener("pointerup", up);
      svg.removeEventListener("pointercancel", up);
    };
    svg.addEventListener("pointermove", move);
    svg.addEventListener("pointerup", up);
    svg.addEventListener("pointercancel", up);
  });
  // Ctrl or ⌘ with the wheel zooms; the plain wheel is left to the page.
  svg.addEventListener("wheel", (event) => {
    if (!event.ctrlKey && !event.metaKey) return;
    event.preventDefault();
    zoomAt(Math.exp(-event.deltaY * 0.0022), event.clientX, event.clientY);
  }, { passive: false });

  const controls = h("div.zoom",
    iconButton("plus", "Zoom in", () => zoomAt(1.25)),
    h("button.icon", { type: "button", title: "Zoom out", "aria-label": "Zoom out", onclick: () => zoomAt(0.8) }, "−"),
    iconButton("fit", "Fit to view", () => canvas.onFit && canvas.onFit()));

  const canvas = { svg, content, overlays, tools, view, toModel, zoomAt, fit, controls, onFit: null };
  return canvas;
}

const STATE_CLASS = { user_task: "person", request: "request", incident: "incident", timer: "timer", message: "timer", child: "active", multi_instance: "active", ready: "active", leaving: "active" };

export function legend() {
  return h("ul.legend",
    h("li", h("span.mark.person", "waiting for a person")),
    h("li", h("span.mark.request", "waiting for a result")),
    h("li", h("span.mark.timer", "waiting for a timer or message")),
    h("li", h("span.mark.incident", "incident")),
    h("li", h("span.mark.done", "completed")));
}

/** `facts` is a list of [label, value] pairs for the title block. */
export function titleBlock(title, facts) {
  const shown = facts.filter(([, value]) => value !== null && value !== undefined && value !== "");
  return h("div.titleblock",
    h("div.tb-title", title),
    h("div.tb-facts", shown.map(([label, value]) => h("div.tb-cell", h("span.tb-label", label), value))));
}

/**
 * A read-only diagram. Options:
 *   title, facts   the title block
 *   withLegend     show the legend of states
 *   onSelect(id)   called when an element is clicked
 */
export function createViewer(model, { title, facts = [], withLegend = false, onSelect } = {}) {
  const canvas = createCanvas();
  const block = h("div.tb-slot");
  const node = h("figure.sheet", canvas.svg, withLegend ? legend() : null, canvas.controls, h("figcaption", block));
  let current = model;

  // Keep the drawing clear of the title block and the legend.
  const fit = () => canvas.fit(extent(current), 1, { top: withLegend ? 28 : 0, bottom: block.offsetHeight || 100 });
  canvas.onFit = fit;

  const setTitle = (newTitle, newFacts) => block.replaceChildren(titleBlock(newTitle, newFacts));
  setTitle(title || model.name || model.id, facts);

  const draw = () => {
    drawModel(current, canvas.content);
    canvas.svg.setAttribute("aria-label", `Process diagram: ${current.name || current.id}`);
  };
  draw();

  if (onSelect) {
    canvas.svg.addEventListener("click", (event) => {
      const shape = event.target.closest(".shape");
      canvas.content.querySelectorAll(".selected").forEach((el) => el.classList.remove("selected"));
      if (shape) shape.classList.add("selected");
      onSelect(shape ? shape.dataset.id : null);
    });
  }

  /** Overlays the state of an instance: `activity` as the server reports
      it ({elements: {id: {activated, completed}}, flows: {id: n}}) and the
      tokens that are waiting somewhere. */
  const setActivity = (activity, tokens = []) => {
    canvas.overlays.replaceChildren();
    const waiting = new Map();
    for (const token of tokens) {
      if (token.state === "multi_instance") continue;
      const list = waiting.get(token.element) || [];
      list.push(token);
      waiting.set(token.element, list);
    }
    for (const shape of canvas.content.querySelectorAll(".shape")) {
      const id = shape.dataset.id;
      const seen = (activity.elements || {})[id];
      const here = waiting.get(id) || [];
      shape.classList.remove("done", "on", "person", "request", "incident", "timer", "active");
      if (here.length) {
        const states = here.map((t) => STATE_CLASS[t.state] || "active");
        const worst = ["incident", "person", "request", "timer", "active"].find((c) => states.includes(c));
        shape.classList.add("on", worst);
      } else if (seen && seen.completed > 0) {
        shape.classList.add("done");
      }
      const el = elementById(current, id);
      const count = here.length > 1 ? here.length : seen && seen.completed > 1 && !here.length ? seen.completed : 0;
      if (el && count) {
        const text = here.length > 1 ? String(count) : `${count}×`;
        const width = 10 + text.length * 7;
        canvas.overlays.append(s("g", { class: here.length ? "badge on" : "badge", transform: `translate(${el.x + el.w - width / 2} ${el.y - 9})` },
          s("rect", { x: 0, y: 0, width, height: 18, rx: 9 }),
          s("text", { x: width / 2, y: 13, "text-anchor": "middle" }, text)));
      }
    }
    for (const flow of canvas.content.querySelectorAll(".flow")) {
      flow.classList.toggle("taken", Boolean((activity.flows || {})[flow.dataset.id]));
    }
  };

  const setModel = (next) => {
    current = next;
    draw();
  };

  // Fit once the figure is in the document and has a size.
  const observer = new ResizeObserver(() => {
    if (canvas.svg.getBoundingClientRect().width) {
      fit();
      observer.disconnect();
    }
  });
  observer.observe(canvas.svg);

  return { node, canvas, fit, setModel, setActivity, setTitle };
}
