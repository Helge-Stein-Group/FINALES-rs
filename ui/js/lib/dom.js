// DOM building without a framework and without inline styles (the page's
// content security policy forbids them).

const SVG_NS = "http://www.w3.org/2000/svg";

function build(el, attrs, children) {
  for (const [name, value] of Object.entries(attrs || {})) {
    if (value === null || value === undefined || value === false) continue;
    if (name.startsWith("on") && typeof value === "function") el.addEventListener(name.slice(2).toLowerCase(), value);
    else if (name === "class") el.setAttribute("class", Array.isArray(value) ? value.filter(Boolean).join(" ") : value);
    else if (name === "dataset") Object.assign(el.dataset, value);
    else if (name === "style") Object.assign(el.style, value);
    else if (name === "value" && "value" in el) el.value = value;
    else if (name === "checked" || name === "selected" || name === "disabled" || name === "open" || name === "hidden" || name === "required" || name === "readOnly" || name === "multiple") el[name] = Boolean(value);
    else el.setAttribute(name, value === true ? "" : value);
  }
  append(el, children);
  return el;
}

export function append(el, children) {
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    el.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  return el;
}

function parseTag(tag) {
  const [name, ...classes] = tag.split(".");
  return [name || "div", classes];
}

/** h("div.rows", {onclick}, child, …): attributes are optional. */
export function h(tag, attrs, ...children) {
  if (attrs instanceof Node || typeof attrs !== "object" || attrs === null || Array.isArray(attrs)) {
    children.unshift(attrs);
    attrs = {};
  }
  const [name, classes] = parseTag(tag);
  const el = document.createElement(name);
  if (classes.length) el.className = classes.join(" ");
  if (attrs.class && classes.length) attrs = { ...attrs, class: [...classes, ...[attrs.class].flat()] };
  return build(el, attrs, children);
}

/** The same for SVG elements. */
export function s(tag, attrs, ...children) {
  if (attrs instanceof Node || typeof attrs !== "object" || attrs === null || Array.isArray(attrs)) {
    children.unshift(attrs);
    attrs = {};
  }
  return build(document.createElementNS(SVG_NS, tag), attrs, children);
}

export function clear(el) {
  el.replaceChildren();
  return el;
}

export function mount(el, ...children) {
  el.replaceChildren();
  return append(el, children);
}

/** Small line icons, drawn here so that no icon set is needed. */
const ICONS = {
  plus: "M8 3v10M3 8h10",
  check: "M3 8.5l3.2 3.2L13 4.8",
  x: "M4 4l8 8M12 4l-8 8",
  undo: "M6 4L3 7l3 3M3 7h6.5a3.5 3.5 0 010 7H7",
  redo: "M10 4l3 3-3 3M13 7H6.5a3.5 3.5 0 000 7H9",
  trash: "M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.6 8.5h5.8l.6-8.5M6.8 7v3.6M9.2 7v3.6",
  up: "M8 12V4M4.5 7.5L8 4l3.5 3.5",
  down: "M8 4v8M4.5 8.5L8 12l3.5-3.5",
  fit: "M3 6V3h3M10 3h3v3M13 10v3h-3M6 13H3v-3",
  download: "M8 3v7M5 7.5L8 10.5l3-3M3.5 13h9",
  upload: "M8 10.5v-7M5 6l3-3 3 3M3.5 13h9",
  play: "M5 3.5v9l7.5-4.5z",
  link: "M6.5 9.5l3-3M7 5l1-1a2.5 2.5 0 013.5 3.5l-1 1M9 11l-1 1a2.5 2.5 0 01-3.5-3.5l1-1",
  edit: "M3 13l.6-2.7L10.8 3l2.2 2.2-7.3 7.2zM9.6 4.2l2.2 2.2",
  refresh: "M12.5 6A5 5 0 003.3 6.8M3.5 10a5 5 0 009.2-.8M12.8 3v3h-3M3.2 13v-3h3",
};

export function icon(name) {
  return s("svg", { viewBox: "0 0 16 16", fill: "none", stroke: "currentColor", "stroke-width": "1.5", "stroke-linecap": "round", "stroke-linejoin": "round", "aria-hidden": "true" },
    s("path", { d: ICONS[name] || "" }));
}
