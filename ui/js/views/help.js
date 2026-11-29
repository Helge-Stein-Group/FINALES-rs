// The guide: the project's documentation, browsable and searchable.

import { h, mount } from "../lib/dom.js";
import { get } from "../lib/api.js";
import { markdown, slug } from "../lib/markdown.js";

let cache = null; // [{id, title, markdown}]

async function pages() {
  if (!cache) {
    const index = await get("/api/v1/guide");
    cache = await Promise.all(index.map((page) => get(`/api/v1/guide/${encodeURIComponent(page.id)}`)));
  }
  return cache;
}

/** Where a path or address mentioned in a page leads inside the guide. */
function linker(all) {
  // A page's id is its file name.
  const byFile = new Map(all.map((page) => [page.id, page.id]));
  byFile.set("README", "tenants");
  return (target) => {
    const doc = /^(?:\.\.?\/)?(?:docs\/|examples\/tenants\/)?(?:tutorials\/)?([\w-]+)\.md(?:#([\w-]+))?$/.exec(target);
    if (doc && byFile.has(doc[1])) return `#/help/${byFile.get(doc[1])}${doc[2] ? `/${doc[2]}` : ""}`;
    if (target === "/docs") return "/docs";
    if (/^#[\w-]+$/.test(target)) return null;
    return null;
  };
}

/** The sections of every page that mention all words of `query`. */
function search(all, query) {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const hits = [];
  for (const page of all) {
    let heading = { text: page.title, id: "" };
    let body = [];
    const flush = () => {
      const text = `${heading.text} ${body.join(" ")}`;
      const lower = text.toLowerCase();
      if (words.every((word) => lower.includes(word))) {
        const at = Math.max(0, lower.indexOf(words[0]) - 60);
        const inTitle = words.every((word) => heading.text.toLowerCase().includes(word));
        hits.push({ page, heading, inTitle, snippet: `${at > 0 ? "…" : ""}${text.slice(at, at + 180).trim()}${at + 180 < text.length ? "…" : ""}` });
      }
    };
    let fenced = false;
    for (const line of page.markdown.split("\n")) {
      if (/^```/.test(line)) fenced = !fenced;
      const match = !fenced && /^(#{1,4})\s+(.*)$/.exec(line);
      if (match) {
        flush();
        heading = { text: match[2].replace(/[`*]/g, ""), id: match[1].length === 1 ? "" : slug(match[2]) };
        body = [];
      } else body.push(line.replace(/[`*|]/g, " ").trim());
    }
    flush();
  }
  return hits.sort((a, b) => Number(b.inTitle) - Number(a.inTitle)).slice(0, 40);
}

export async function help(ctx, id, section) {
  const all = await pages();
  const page = all.find((p) => p.id === id) || all[0];
  ctx.title(`${page.title} · Help`);
  const link = linker(all);
  const { node, headings } = markdown(page.markdown, { link });
  const article = h("article.help-page", node);
  const results = h("div.help-results", { hidden: true });
  const box = h("input", { type: "search", placeholder: "Search the guide", "aria-label": "Search the guide" });
  box.addEventListener("input", () => {
    const query = box.value.trim();
    article.hidden = Boolean(query);
    results.hidden = !query;
    if (!query) return;
    const hits = search(all, query);
    mount(results, h("h1", `Results for “${query}”`),
      hits.length ? h("ul.help-hits", hits.map((hit) => h("li",
        h("a", { href: `#/help/${hit.page.id}${hit.heading.id ? `/${hit.heading.id}` : ""}` }, hit.heading.text),
        h("span.muted.small", ` ${hit.page.title}`), h("p.muted.small", hit.snippet))))
        : h("p.muted", "No matches."));
  });
  const outline = headings.filter((heading) => heading.level === 2);
  const nav = h("nav.help-nav", { "aria-label": "Guide" },
    box,
    [...new Set(all.map((p) => p.group))].map((group) => [
      h("h2.help-group", group),
      h("ul", all.filter((p) => p.group === group).map((p) => h("li",
        h("a", { href: `#/help/${p.id}`, "aria-current": p.id === page.id ? "page" : null }, p.title),
        p.id === page.id && outline.length ? h("ul", outline.map((heading) => h("li", h("a", { href: `#/help/${page.id}/${heading.id}` }, heading.text)))) : null)))]),
    h("p.small", h("a", { href: "/docs", target: "_blank", rel: "noopener" }, "HTTP API reference")));
  const host = h("div.help", nav, h("div.help-main", article, results));
  // Go to the section once the page is in the document.
  requestAnimationFrame(() => {
    const target = section && host.querySelector(`#md-${CSS.escape(section)}`);
    if (target) target.scrollIntoView();
    else window.scrollTo(0, 0);
  });
  return host;
}
