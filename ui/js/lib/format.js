// Presentation of dates, ids and values.

const dateTime = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
const timeOnly = new Intl.DateTimeFormat(undefined, { timeStyle: "medium" });
const relative = new Intl.RelativeTimeFormat(undefined, { numeric: "auto" });

export function when(iso) {
  if (!iso) return "";
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? String(iso) : dateTime.format(date);
}

export function clock(iso) {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? "" : timeOnly.format(date);
}

/** "3 minutes ago", "in 2 days". */
export function ago(iso) {
  if (!iso) return "";
  const seconds = (new Date(iso).getTime() - Date.now()) / 1000;
  if (Number.isNaN(seconds)) return String(iso);
  const steps = [[60, "second"], [60, "minute"], [24, "hour"], [30, "day"], [12, "month"], [Infinity, "year"]];
  let value = seconds;
  for (const [size, unit] of steps) {
    if (Math.abs(value) < size) return relative.format(Math.round(value), unit);
    value /= size;
  }
  return when(iso);
}

export function duration(fromIso, toIso) {
  const ms = new Date(toIso || Date.now()).getTime() - new Date(fromIso).getTime();
  if (!Number.isFinite(ms) || ms < 0) return "";
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min ${s % 60} s`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
  return `${Math.floor(s / 86400)} d ${Math.floor((s % 86400) / 3600)} h`;
}

/** The end of an id. Ids begin with the time they were made, so those of
    one minute start alike; their ends tell them apart. */
export const shortId = (id) => (id ? String(id).slice(-8) : "");

export function plural(count, one, many) {
  return `${count} ${count === 1 ? one : many || one + "s"}`;
}

export function capability(quantity, method) {
  return `${quantity} / ${Array.isArray(method) ? method.join(", ") : method}`;
}

/** A value for display in a table cell: short, one line. */
export function brief(value, limit = 60) {
  if (value === null || value === undefined) return "";
  const text = typeof value === "string" ? value : JSON.stringify(value);
  return text.length > limit ? text.slice(0, limit - 1) + "…" : text;
}

export function download(filename, text, type = "application/octet-stream") {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** A docstring from the published schemas, without its Sphinx directives. */
export function cleanDoc(text) {
  const plain = String(text || "").split(/\s:(?:param|type|return|rtype)\b/)[0].replace(/\s+/g, " ").trim();
  return plain === "Subclass" ? "" : plain;
}
