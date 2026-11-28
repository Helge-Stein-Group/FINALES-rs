// Drawing a process model as SVG. The BPMN symbols are drawn here, by
// hand; colours and line weights come from the stylesheet.

import { s } from "../lib/dom.js";
import { family, elementById } from "./model.js";

/** Breaks a label into lines of at most `width` characters. */
export function wrap(text, width, maxLines = 4) {
  const words = String(text || "").trim().split(/\s+/).filter(Boolean);
  const lines = [];
  let line = "";
  for (const word of words) {
    if (line && (line + " " + word).length > width) {
      lines.push(line);
      line = word;
    } else {
      line = line ? line + " " + word : word;
    }
  }
  if (line) lines.push(line);
  if (lines.length > maxLines) {
    lines.length = maxLines;
    lines[maxLines - 1] = lines[maxLines - 1].replace(/.{0,2}$/, "…");
  }
  return lines.map((l) => (l.length > width + 4 ? l.slice(0, width + 3) + "…" : l));
}

function label(lines, x, y, cls, lineHeight = 14) {
  const text = s("text", { class: cls, x, y, "text-anchor": "middle" });
  lines.forEach((line, i) => text.append(s("tspan", { x, dy: i ? lineHeight : 0 }, line)));
  return text;
}

// Glyphs are drawn in a 16 x 16 box.
const GLYPHS = {
  person: "M8 7.2a2.6 2.6 0 100-5.2 2.6 2.6 0 000 5.2zM3 14c0-3 2.2-4.8 5-4.8s5 1.8 5 4.8",
  // An Erlenmeyer flask: a request for a measurement, a simulation, a service.
  flask: "M6 2h4M6.8 2v4.2L3.2 12.6a1 1 0 00.9 1.4h7.8a1 1 0 00.9-1.4L9.2 6.2V2M5 10h6",
  script: "M4 2.5h8v11H4zM6 5.5h4M6 8h4M6 10.5h2.5",
  envelope: "M2.5 4h11v8.5h-11zM2.5 4.5L8 9l5.5-4.5",
  clock: "M8 4.2V8l2.4 1.6",
  // A calendar page: what was booked and when the result is due.
  calendar: "M2.5 4h11v9.5h-11zM2.5 7h11M5.5 2.5v3M10.5 2.5v3M5.5 10h2",
  cross: "M4.5 4.5l7 7M11.5 4.5l-7 7",
  plus: "M8 3.5v9M3.5 8h9",
};

function glyph(name, x, y, size = 16, cls = "glyph") {
  return s("path", { class: cls, d: GLYPHS[name], transform: `translate(${x} ${y}) scale(${size / 16})` });
}

const short = (text, max) => (text.length > max ? text.slice(0, max - 1) + "…" : text);

/** Whether lines leave or reach `el` at its top or bottom, where a label
    placed outside the symbol would sit on them. */
function usedSides(el, model) {
  const used = { top: false, bottom: false };
  if (!model) return used;
  for (const flow of model.flows) {
    const points = flow.waypoints || [];
    if (points.length < 2) continue;
    const at = flow.source === el.id ? points[0] : flow.target === el.id ? points[points.length - 1] : null;
    if (!at) continue;
    if (Math.abs(at.y - el.y) < 3) used.top = true;
    if (Math.abs(at.y - (el.y + el.h)) < 3) used.bottom = true;
  }
  return used;
}

/** A label outside a symbol: underneath, or on top when lines run below. */
function outsideLabel(el, lines, model) {
  if (el.type === "boundaryEvent") {
    // Beside the event, clear of the step above and the line below.
    const text = s("text", { class: "name outside", x: el.x - 5, y: el.y + el.h + 6, "text-anchor": "end" });
    lines.forEach((line, i) => text.append(s("tspan", { x: el.x - 5, dy: i ? 14 : 0 }, line)));
    return text;
  }
  const used = usedSides(el, model);
  const above = used.bottom && !used.top;
  const y = above ? el.y - 8 - (lines.length - 1) * 14 : el.y + el.h + 15;
  return label(lines, el.x + el.w / 2, y, "name outside");
}

function drawActivity(el) {
  const g = [];
  const call = el.type === "callActivity";
  g.push(s("rect", { class: call ? "outline thick" : "outline", x: el.x, y: el.y, width: el.w, height: el.h, rx: 4 }));
  const marker = el.impl === "request" ? "flask" : el.impl === "schedule" ? "calendar" : el.impl === "reply" ? "envelope" : el.type === "userTask" ? "person" : el.type === "scriptTask" ? "script" : null;
  if (marker) g.push(glyph(marker, el.x + 7, el.y + 7, 15, el.impl === "reply" ? "glyph solid" : "glyph"));
  const capability = el.impl === "request" && el.quantity ? `${el.quantity} / ${(el.methods || []).join(", ") || "?"}` : null;
  const lines = wrap(el.name || (capability ? "" : ""), Math.floor(el.w / 6.6), capability ? 2 : 3);
  const mid = el.y + el.h / 2 - (capability ? 6 : 0);
  if (lines.length) g.push(label(lines, el.x + el.w / 2, mid - (lines.length - 1) * 7 + 4, "name"));
  if (capability) g.push(s("text", { class: "detail", x: el.x + el.w / 2, y: el.y + el.h - 9, "text-anchor": "middle" }, short(capability, Math.floor((el.w - 8) / 5.6))));
  // Markers along the bottom edge: repetition and "calls a process".
  const bottom = [];
  if (el.multi) bottom.push(el.multi.sequential ? "M-5 -4h10M-5 0h10M-5 4h10" : "M-4 -5v10M0 -5v10M4 -5v10");
  if (call) bottom.push("M-6 -6h12v12h-12zM0 -3.5v7M-3.5 0h7");
  bottom.forEach((d, i) => {
    const x = el.x + el.w / 2 + (i - (bottom.length - 1) / 2) * 18;
    g.push(s("path", { class: "glyph", d, transform: `translate(${x} ${el.y + el.h - (capability ? 24 : 10)})` }));
  });
  return g;
}

function drawEvent(el, model) {
  const g = [];
  const cx = el.x + el.w / 2;
  const cy = el.y + el.h / 2;
  const r = el.w / 2;
  const end = el.type === "endEvent";
  const middle = el.type === "intermediateCatchEvent" || el.type === "intermediateThrowEvent" || el.type === "boundaryEvent";
  const dashed = el.type === "boundaryEvent" && el.interrupting === false;
  g.push(s("circle", { class: ["outline", end && "thick", dashed && "dashed"].filter(Boolean).join(" "), cx, cy, r: end ? r - 1.5 : r }));
  if (middle) g.push(s("circle", { class: dashed ? "outline dashed" : "outline", cx, cy, r: r - 3.5 }));
  const inner = middle ? 14 : 16;
  const at = (size) => [cx - size / 2, cy - size / 2];
  if (el.trigger === "timer") {
    g.push(s("circle", { class: "glyph", cx, cy, r: 6.5 }));
    g.push(glyph("clock", ...at(16), 16));
  } else if (el.trigger === "message") {
    g.push(glyph("envelope", ...at(inner), inner));
  } else if (el.trigger === "capability") {
    g.push(glyph("flask", ...at(17), 17));
  } else if (el.trigger === "reply") {
    g.push(glyph("flask", ...at(17), 17, "glyph solid"));
  } else if (el.trigger === "terminate") {
    g.push(s("circle", { class: "glyph solid", cx, cy, r: r - 7 }));
  } else if (el.trigger) {
    g.push(s("text", { class: "detail", x: cx, y: cy + 4, "text-anchor": "middle" }, "?"));
  }
  const caption = el.name || (el.trigger === "capability" && el.quantity ? `${el.quantity} / ${el.method}` : "");
  const lines = wrap(caption, 20, 3);
  if (lines.length) g.push(outsideLabel(el, lines, model));
  return g;
}

function drawGateway(el, model) {
  const cx = el.x + el.w / 2;
  const cy = el.y + el.h / 2;
  const g = [s("path", { class: "outline", d: `M${cx} ${el.y}L${el.x + el.w} ${cy}L${cx} ${el.y + el.h}L${el.x} ${cy}Z` })];
  const sign = el.type === "exclusiveGateway" ? "cross" : el.type === "parallelGateway" ? "plus" : null;
  if (sign) g.push(glyph(sign, cx - 11, cy - 11, 22, "glyph heavy"));
  else g.push(s("circle", { class: "glyph", cx, cy, r: 8 }));
  const lines = wrap(el.name, 20, 2);
  if (lines.length) g.push(outsideLabel(el, lines, model));
  return g;
}

/** The SVG group for one element. */
export function drawElement(el, model) {
  const group = family(el.type);
  const parts = group === "activity" ? drawActivity(el) : group === "event" ? drawEvent(el, model) : drawGateway(el, model);
  const unsupported = ["subProcess", "inclusiveGateway", "eventBasedGateway", "complexGateway", "businessRuleTask", "intermediateThrowEvent"].includes(el.type) && el.trigger !== "reply";
  return s("g", { class: ["shape", group, unsupported && "unsupported"].filter(Boolean).join(" "), "data-id": el.id }, parts);
}

/** A path through the waypoints with slightly rounded corners. */
export function flowPath(points, radius = 9) {
  if (points.length < 2) return "";
  let d = `M${points[0].x} ${points[0].y}`;
  for (let i = 1; i < points.length - 1; i += 1) {
    const [p, q, r] = [points[i - 1], points[i], points[i + 1]];
    const lenIn = Math.hypot(q.x - p.x, q.y - p.y);
    const lenOut = Math.hypot(r.x - q.x, r.y - q.y);
    const cut = Math.min(radius, lenIn / 2, lenOut / 2);
    if (cut < 1) {
      d += `L${q.x} ${q.y}`;
      continue;
    }
    const a = { x: q.x - ((q.x - p.x) / lenIn) * cut, y: q.y - ((q.y - p.y) / lenIn) * cut };
    const b = { x: q.x + ((r.x - q.x) / lenOut) * cut, y: q.y + ((r.y - q.y) / lenOut) * cut };
    d += `L${a.x} ${a.y}Q${q.x} ${q.y} ${b.x} ${b.y}`;
  }
  const last = points[points.length - 1];
  return d + `L${last.x} ${last.y}`;
}

function arrowHead(points) {
  const tip = points[points.length - 1];
  const from = points[points.length - 2];
  const angle = (Math.atan2(tip.y - from.y, tip.x - from.x) * 180) / Math.PI;
  return s("path", { class: "head", d: "M0 0L-9.5 -3.3L-7 0L-9.5 3.3Z", transform: `translate(${tip.x} ${tip.y}) rotate(${angle})` });
}

/** The SVG group for one sequence flow. */
export function drawFlow(flow, model) {
  const points = flow.waypoints || [];
  const g = s("g", { class: "flow", "data-id": flow.id });
  if (points.length < 2) return g;
  const d = flowPath(points);
  g.append(s("path", { class: "hit", d }), s("path", { class: "line", d }), arrowHead(points));
  const source = elementById(model, flow.source);
  const [p0, p1] = points;
  const horizontal = Math.abs(p1.x - p0.x) >= Math.abs(p1.y - p0.y);
  const dir = horizontal ? Math.sign(p1.x - p0.x) || 1 : Math.sign(p1.y - p0.y) || 1;
  if (source && source.default === flow.id) {
    // The default path of a decision: a stroke across its first segment.
    const [x, y] = horizontal ? [p0.x + 10 * dir, p0.y] : [p0.x, p0.y + 10 * dir];
    g.append(s("path", { class: "line", d: horizontal ? `M${x - 3} ${y + 6}L${x + 3} ${y - 6}` : `M${x - 6} ${y + 3}L${x + 6} ${y - 3}` }));
  }
  const caption = flow.name || (flow.condition ? flow.condition.replace(/^=\s*/, "") : "");
  if (caption) {
    const text = short(caption, 26);
    const [x, y, anchor] = horizontal ? [p0.x + 8 * dir, p0.y - 7, dir > 0 ? "start" : "end"] : [p0.x + 7, p0.y + (dir > 0 ? 16 : -9), "start"];
    g.append(s("text", { class: flow.name ? "name outside" : "detail", x, y, "text-anchor": anchor }, text));
  }
  return g;
}

/** Draws the whole model into `layer` (an SVG group), flows underneath. */
export function drawModel(model, layer) {
  layer.replaceChildren();
  const flows = s("g", { class: "flows" });
  const shapes = s("g", { class: "shapes" });
  for (const flow of model.flows) flows.append(drawFlow(flow, model));
  // Boundary events sit on top of the activity they are attached to.
  const ordered = [...model.elements].sort((a, b) => (a.type === "boundaryEvent") - (b.type === "boundaryEvent"));
  for (const el of ordered) shapes.append(drawElement(el, model));
  layer.append(flows, shapes);
}
