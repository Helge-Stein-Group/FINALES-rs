// Markdown as the guide uses it, turned into DOM nodes: headings,
// paragraphs, lists, tables, code blocks, quotes; `code`, **bold**,
// *italic* and [links](…). Nothing is ever parsed as HTML.

import { h } from "./dom.js";

export const slug = (text) => text.toLowerCase().replace(/[`*_]/g, "").replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");

/** Inline markup. `link(target)` turns a link target or a code span into
    an href, or returns null to leave it as text. */
function inline(text, link) {
  const out = [];
  const pattern = /(`[^`]+`)|(\*\*[^*]+\*\*)|(\*[^*\s][^*]*\*)|(\[[^\]]+\]\([^)\s]+\))|(https?:\/\/[^\s)]+[^\s).,;])/g;
  let last = 0;
  for (let match = pattern.exec(text); match; match = pattern.exec(text)) {
    if (match.index > last) out.push(text.slice(last, match.index));
    const token = match[0];
    if (match[1]) {
      const code = token.slice(1, -1);
      const href = link(code);
      out.push(href ? h("a", { href }, h("code", code)) : h("code", code));
    } else if (match[2]) out.push(h("strong", inline(token.slice(2, -2), link)));
    else if (match[3]) out.push(h("em", inline(token.slice(1, -1), link)));
    else if (match[4]) {
      const [, label, target] = /^\[([^\]]+)\]\(([^)\s]+)\)$/.exec(token);
      const href = link(target) || (/^https?:\/\//.test(target) ? target : null);
      out.push(href ? h("a", { href, rel: href.startsWith("http") ? "noreferrer" : null }, inline(label, link)) : inline(label, link));
    } else out.push(h("a", { href: token, rel: "noreferrer" }, token));
    last = match.index + token.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

const cells = (line) => line.trim().replace(/^\||\|$/g, "").split(/(?<!\\)\|/).map((cell) => cell.trim().replace(/\\\|/g, "|"));
const listItem = /^(\s*)([-*]|\d+\.)\s+(.*)$/;

/**
 * Renders `source`. Returns { node, headings: [{level, text, id}] }.
 */
export function markdown(source, { link = () => null } = {}) {
  const lines = source.replace(/\r\n/g, "\n").split("\n");
  const node = h("div.md");
  const headings = [];
  const used = new Set();
  let i = 0;

  // Reads list items at `indent`, with their nested lists and wrapped lines.
  function list(indent) {
    const ordered = /^\s*\d+\./.test(lines[i]);
    const el = h(ordered ? "ol" : "ul");
    while (i < lines.length) {
      const match = listItem.exec(lines[i]);
      if (!match || match[1].length !== indent) break;
      const parts = [match[3]];
      const children = [];
      i += 1;
      while (i < lines.length) {
        const next = listItem.exec(lines[i]);
        if (next && next[1].length > indent) {
          children.push(list(next[1].length));
        } else if (next || lines[i].trim() === "") {
          // A blank line ends the item unless more of it follows, indented.
          if (!next && /^\s+\S/.test(lines[i + 1] || "") && !listItem.test(lines[i + 1])) {
            i += 1;
            continue;
          }
          break;
        } else if (/^\s+\S/.test(lines[i]) || !/^(#{1,6}\s|```|\||>)/.test(lines[i])) {
          parts.push(lines[i].trim());
          i += 1;
        } else break;
      }
      el.append(h("li", inline(parts.join(" "), link), children));
    }
    return el;
  }

  while (i < lines.length) {
    const line = lines[i];
    if (line.trim() === "") {
      i += 1;
    } else if (/^```/.test(line)) {
      const body = [];
      i += 1;
      while (i < lines.length && !/^```/.test(lines[i])) body.push(lines[i++]);
      i += 1;
      node.append(h("pre.block", h("code", body.join("\n"))));
    } else if (/^#{1,6}\s/.test(line)) {
      const level = line.match(/^#+/)[0].length;
      const text = line.slice(level).trim();
      let id = slug(text) || "section";
      for (let n = 2; used.has(id); n += 1) id = `${slug(text)}-${n}`;
      used.add(id);
      headings.push({ level, text: text.replace(/[`*]/g, ""), id });
      node.append(h(`h${Math.min(level, 4)}`, { id: `md-${id}` }, inline(text, link)));
      i += 1;
    } else if (/^\s*\|/.test(line) && /^\s*\|?[\s:|-]+\|?\s*$/.test(lines[i + 1] || "")) {
      const head = cells(line);
      i += 2;
      const rows = [];
      while (i < lines.length && /^\s*\|/.test(lines[i])) rows.push(cells(lines[i++]));
      node.append(h("div.tablewrap", h("table", h("thead", h("tr", head.map((cell) => h("th", inline(cell, link))))),
        h("tbody", rows.map((row) => h("tr", row.map((cell) => h("td", inline(cell, link)))))))));
    } else if (/^>\s?/.test(line)) {
      const body = [];
      while (i < lines.length && /^>\s?/.test(lines[i])) body.push(lines[i++].replace(/^>\s?/, ""));
      node.append(h("blockquote", inline(body.join(" "), link)));
    } else if (listItem.test(line)) {
      node.append(list(listItem.exec(line)[1].length));
    } else if (/^\s{4,}\S/.test(line)) {
      const body = [];
      while (i < lines.length && (/^\s{4,}\S/.test(lines[i]) || (lines[i].trim() === "" && /^\s{4,}\S/.test(lines[i + 1] || "")))) body.push(lines[i++].replace(/^ {4}/, ""));
      node.append(h("pre.block", h("code", body.join("\n"))));
    } else {
      const body = [];
      while (i < lines.length && lines[i].trim() !== "" && !/^(#{1,6}\s|```|>)/.test(lines[i]) && !listItem.test(lines[i]) && !(/^\s*\|/.test(lines[i]) && /^\s*\|?[\s:|-]+\|?\s*$/.test(lines[i + 1] || ""))) body.push(lines[i++].trim());
      node.append(h("p", inline(body.join(" "), link)));
    }
  }
  return { node, headings };
}
