// Notes and attachments: what people document about a task, an instance
// or a request, with photos, voice memos and files.

import { h, mount, icon } from "./dom.js";
import { get, del, getBlob } from "./api.js";
import { toast, act } from "./widgets.js";
import { when, download } from "./format.js";
import * as outbox from "./outbox.js";

const urls = new Set();

/** Frees the object URLs of files shown so far. Call when leaving a view. */
export function releaseFiles() {
  for (const url of urls) URL.revokeObjectURL(url);
  urls.clear();
}

function size(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} kB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

/** One attachment: a picture, a player, or a link to save it. */
export function attachmentView(a, { onRemoved, user } = {}) {
  const slot = h("div.att-body");
  const load = async () => {
    const blob = await getBlob(`/api/v1/attachments/${encodeURIComponent(a.id)}/content`);
    const url = URL.createObjectURL(blob);
    urls.add(url);
    return [blob, url];
  };
  const save = h("button.quiet", { type: "button", onclick: (e) => act(e.currentTarget, async () => { const [blob] = await load(); download(a.filename, blob, a.content_type); }) }, "Download");
  if (a.content_type.startsWith("image/")) {
    load().then(([, url]) => mount(slot, h("img", { src: url, alt: a.caption || a.filename, loading: "lazy" }))).catch(() => mount(slot, h("span.muted.small", "Image could not be loaded.")));
  } else if (a.content_type.startsWith("audio/")) {
    const play = h("button", { type: "button" }, icon("play"), "Play");
    play.addEventListener("click", () => act(play, async () => { const [, url] = await load(); mount(slot, h("audio", { controls: true, src: url, autoplay: true })); }));
    mount(slot, play);
  }
  const remove = onRemoved && user && (a.created_by === user.username || user.is_admin)
    ? h("button.quiet", { type: "button", onclick: (e) => act(e.currentTarget, async () => { await del(`/api/v1/attachments/${encodeURIComponent(a.id)}`); onRemoved(); }) }, "Remove")
    : null;
  return h("figure.att", slot, h("figcaption", h("span.att-name", a.caption || a.filename), h("span.muted.small", `${size(a.size)}, ${a.created_by}, ${when(a.created_at)}`), h("span.att-actions", save, remove)));
}

/**
 * The controls to add a note, a photo, a voice memo or a file.
 * `target()` returns what it belongs to: {kind, id}.
 */
export function composer(target, { onSent = () => {}, large = false } = {}) {
  const text = h("textarea", { rows: large ? 4 : 2, placeholder: "Note (optional)", "aria-label": "Note" });
  const picked = [];
  const list = h("ul.picked");
  const drawPicked = () => mount(list, picked.map((file, i) => h("li", h("span", file.name), h("span.muted.small", size(file.blob.size)), h("button.quiet", { type: "button", onclick: () => { picked.splice(i, 1); drawPicked(); } }, "Remove"))));
  const add = (files) => {
    for (const file of files) picked.push({ name: file.name || `file-${picked.length + 1}`, blob: file });
    drawPicked();
  };
  const input = (attrs) => {
    const control = h("input", { type: "file", hidden: true, ...attrs });
    control.addEventListener("change", () => { add(control.files); control.value = ""; });
    return control;
  };
  const camera = input({ accept: "image/*", capture: "environment" });
  const microphone = input({ accept: "audio/*", capture: "user" });
  const any = input({ multiple: true });

  // A voice memo is recorded here where the browser allows it (a secure
  // page and a microphone); otherwise the device's own recorder is asked.
  let recorder = null;
  let started = 0;
  let ticker = null;
  const voice = h("button", { type: "button" }, "Record voice memo");
  voice.addEventListener("click", async () => {
    if (recorder) {
      recorder.stop();
      return;
    }
    if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia || !window.MediaRecorder) {
      microphone.click();
      return;
    }
    let stream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    } catch {
      microphone.click();
      return;
    }
    const chunks = [];
    recorder = new MediaRecorder(stream);
    recorder.addEventListener("dataavailable", (event) => chunks.push(event.data));
    recorder.addEventListener("stop", () => {
      clearInterval(ticker);
      stream.getTracks().forEach((track) => track.stop());
      const type = recorder.mimeType || "audio/webm";
      const extension = type.includes("mp4") ? "m4a" : type.includes("ogg") ? "ogg" : "webm";
      const stamp = new Date().toISOString().slice(0, 19).replace(/[:T]/g, "-");
      picked.push({ name: `memo-${stamp}.${extension}`, blob: new Blob(chunks, { type: type.split(";")[0] }) });
      recorder = null;
      voice.textContent = "Record voice memo";
      voice.classList.remove("recording");
      drawPicked();
    });
    recorder.start();
    started = Date.now();
    voice.classList.add("recording");
    const tick = () => { const s = Math.floor((Date.now() - started) / 1000); voice.textContent = `Stop recording (${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")})`; };
    tick();
    ticker = setInterval(tick, 500);
  });

  const submit = h("button.primary", { type: "submit" }, "Save");
  const form = h("form", { class: large ? "composer large" : "composer" },
    text,
    h("div.composer-add", h("button", { type: "button", onclick: () => camera.click() }, "Take photo"), voice, h("button", { type: "button", onclick: () => any.click() }, "Add files"), camera, microphone, any),
    list,
    h("div", submit));
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (recorder) recorder.stop();
    if (!text.value.trim() && !picked.length) {
      toast("Add a note or a file first.", true);
      return;
    }
    await act(submit, async () => {
      const outcome = await outbox.send({ target: target(), text: text.value.trim(), files: [...picked] });
      text.value = "";
      picked.length = 0;
      drawPicked();
      toast(outcome === "sent" ? "Saved." : outcome === "kept" ? "The server cannot be reached. Saved on this device to send later." : "Saved on this device to send later.");
      onSent(outcome);
    });
  });
  return form;
}

/** Notes and attachments of one thing, with the controls to add more. */
export function journal(kind, id, { user, title = "Notes and files", readOnly = false } = {}) {
  const list = h("div.journal-list");
  const load = async () => {
    const data = await get("/api/v1/journal", { target_kind: kind, target_id: id });
    const removeNote = (note) => (user && (note.created_by === user.username || user.is_admin)
      ? h("button.quiet", { type: "button", onclick: (e) => act(e.currentTarget, async () => { await del(`/api/v1/notes/${encodeURIComponent(note.id)}`); load(); }) }, "Remove") : null);
    mount(list,
      data.notes.map((note) => h("article.note",
        note.text ? h("p.note-text", note.text) : null,
        note.attachments.length ? h("div.atts", note.attachments.map((a) => attachmentView(a, { user, onRemoved: load }))) : null,
        h("p.muted.small", `${note.created_by}, ${when(note.created_at)} `, removeNote(note)))),
      data.attachments.length ? h("div.atts", data.attachments.map((a) => attachmentView(a, { user, onRemoved: load }))) : null,
      !data.notes.length && !data.attachments.length ? h("p.muted", "No notes or files yet.") : null);
  };
  load().catch(() => mount(list, h("p.muted", "Notes could not be loaded.")));
  return h("section.journal", h("div.sectionhead", h("h3", title)), list, readOnly ? null : composer(() => ({ kind, id }), { onSent: (outcome) => outcome === "sent" && load() }));
}
