// Capture: document something on the spot, with a photo, a voice memo or
// a few words. Made for a phone in one hand.

import { h, mount } from "../lib/dom.js";
import { get } from "../lib/api.js";
import { pageHead, toast, act } from "../lib/widgets.js";
import { when } from "../lib/format.js";
import { composer, attachmentView, releaseFiles } from "../lib/journal.js";
import * as outbox from "../lib/outbox.js";

export async function capture(ctx) {
  ctx.title("Capture");
  ctx.onLeave(releaseFiles);
  // What a capture can belong to: the things this person is working on.
  const [tasks, work, instances] = await Promise.all([
    get("/api/v1/tasks", { view: "open", limit: 50 }).catch(() => ({ items: [] })),
    get("/api/v1/work").catch(() => []),
    get("/api/v1/instances", { state: "active", limit: 30 }).catch(() => ({ items: [] })),
  ]);
  const choices = [
    ["none:", "None"],
    ...tasks.items.map((t) => [`task:${t.key}`, `Task: ${t.name}${t.business_key ? ` (${t.business_key})` : ""}`]),
    ...work.map((w) => [`request:${w.request.uuid}`, `Request: ${w.request.quantity} / ${w.methods.join(", ")}`]),
    ...instances.items.map((i) => [`instance:${i.key}`, `Process: ${i.process_name || i.process_id}${i.business_key ? ` (${i.business_key})` : ""}`]),
  ];
  const wanted = ctx.query.about || "none:";
  const about = h("select", { "aria-label": "Related to" }, choices.map(([value, label]) => h("option", { value, selected: value === wanted }, label)));
  const target = () => {
    const [kind, ...rest] = about.value.split(":");
    return { kind, id: rest.join(":") };
  };

  const pending = h("div");
  const recent = h("div");
  const drawPending = async () => {
    const waiting = await outbox.waiting();
    mount(pending, waiting.length ? h("div.notice.warn",
      h("strong", waiting.length === 1 ? "1 capture is waiting. " : `${waiting.length} captures are waiting. `),
      "Sent automatically when the server is reachable. ",
      h("button", { type: "button", onclick: (e) => act(e.currentTarget, async () => { const sent = await outbox.flush(); if (sent) toast(`Sent ${sent}.`); else if ((await outbox.waiting()).length) toast("Not sent yet. The server cannot be reached."); drawPending(); drawRecent(); }) }, "Send now")) : null);
  };
  const drawRecent = async () => {
    try {
      const mine = await get("/api/v1/journal", { mine: "true" });
      const entries = [
        ...mine.notes.map((n) => ({ at: n.created_at, node: h("article.note", n.text ? h("p.note-text", n.text) : null,
          n.attachments.length ? h("div.atts", n.attachments.map((a) => attachmentView(a))) : null,
          h("p.muted.small", when(n.created_at), n.target_kind !== "none" ? `, ${n.target_kind}` : "")) })),
        ...mine.attachments.map((a) => ({ at: a.created_at, node: h("div.atts", attachmentView(a)) })),
      ].sort((x, y) => y.at.localeCompare(x.at)).slice(0, 12);
      mount(recent, entries.length ? entries.map((e) => e.node) : h("p.muted", "No captures yet."));
    } catch {
      mount(recent, h("p.muted", "Recent captures could not be loaded."));
    }
  };
  await Promise.all([drawPending(), drawRecent()]);
  const retry = () => outbox.flush().then(() => { drawPending(); drawRecent(); }).catch(() => {});
  window.addEventListener("online", retry);
  ctx.onLeave(() => window.removeEventListener("online", retry));

  return h("div.capture",
    pageHead("Capture", "Add a photo, voice memo or note."),
    pending,
    h("label.field", h("span.label", "Related to"), about),
    composer(target, { large: true, onSent: () => { drawPending(); drawRecent(); } }),
    h("section", h("div.sectionhead", h("h2", "Recent captures")), recent));
}
