// Notes and files that could not be sent yet. They wait in the browser's
// own database (IndexedDB) and go out when the server can be reached
// again, so that a photo taken in a room without reception is not lost.

import { post, uploadFile, currentUser } from "./api.js";
import { toast } from "./widgets.js";

const DB = "finales-outbox";
const STORE = "captures";

function open() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(DB, 1);
    request.onupgradeneeded = () => request.result.createObjectStore(STORE, { keyPath: "id", autoIncrement: true });
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function run(mode, action) {
  const db = await open();
  try {
    return await new Promise((resolve, reject) => {
      const transaction = db.transaction(STORE, mode);
      const request = action(transaction.objectStore(STORE));
      transaction.oncomplete = () => resolve(request ? request.result : undefined);
      transaction.onerror = () => reject(transaction.error);
    });
  } finally {
    db.close();
  }
}

/** Sends one capture: a note (if there is text) with its files, or the
    files alone, attached to `target`. What has gone out is taken off the
    capture, so that a second attempt continues where the first stopped. */
async function deliver(capture) {
  if (capture.text) {
    const note = await post("/api/v1/notes", { text: capture.text, target_kind: capture.target.kind, target_id: capture.target.id });
    capture.label = label(capture);
    capture.text = "";
    capture.target = { kind: "note", id: note.id };
  }
  while (capture.files.length) {
    const file = capture.files[0];
    await uploadFile(file.blob, capture.target, { filename: file.name });
    capture.files = capture.files.slice(1);
  }
}

/** A few words that name a capture to the person who made it. */
function label(capture) {
  if (capture.label) return capture.label;
  const text = String(capture.text || "").replace(/\s+/g, " ").trim();
  if (text) return text.length > 40 ? `${text.slice(0, 40)}…` : text;
  const names = (capture.files || []).map((file) => file.name);
  return names.length > 2 ? `${names.slice(0, 2).join(", ")}, …` : names.join(", ") || "capture";
}

/** Answers that will be the same next time: the capture cannot be sent. */
const REFUSED = new Set([400, 404, 410, 413, 422]);
/** Answers after which nothing else is tried for now. */
const later = (status) => status === 0 || status === 401 || status === 429 || status >= 500 || typeof status !== "number";

/**
 * Sends a capture now, or keeps it for later when the server cannot be
 * reached ("kept") or the session has ended ("held"). Returns "sent"
 * otherwise. Other failures are thrown.
 */
export async function send(capture) {
  const user = currentUser();
  if (!user) throw new Error("Sign in to save this.");
  const mine = { ...capture, files: [...(capture.files || [])] };
  try {
    await deliver(mine);
    return "sent";
  } catch (error) {
    if (error.status !== 0 && error.status !== 401) throw error;
    await run("readwrite", (store) => store.add({ ...mine, user, kept_at: new Date().toISOString() }));
    return error.status === 0 ? "kept" : "held";
  }
}

async function all() {
  return (await run("readonly", (store) => store.getAll())) || [];
}

/** The captures of whoever is signed in that have not been sent yet.
    Those of other people are left alone until they sign in here again. */
export async function waiting() {
  const user = currentUser();
  if (!user) return [];
  try {
    return (await all()).filter((capture) => capture.user === user);
  } catch {
    return [];
  }
}

/** Removes the captures of whoever is signed in from this device. */
export async function discard() {
  for (const capture of await waiting()) await run("readwrite", (store) => store.delete(capture.id));
}

let flushing = null;

/** Tries to send what waits for whoever is signed in. Returns how many
    went out. */
export function flush() {
  if (!flushing) flushing = sendWaiting().finally(() => { flushing = null; });
  return flushing;
}

async function sendWaiting() {
  let sent = 0;
  const user = currentUser();
  for (const capture of await waiting()) {
    // Somebody else may have signed in meanwhile.
    if (currentUser() !== user) break;
    try {
      await deliver(capture);
    } catch (error) {
      if (REFUSED.has(error.status)) {
        // It would fail the same way every time.
        await run("readwrite", (store) => store.delete(capture.id));
        toast(`Not sent and removed: “${label(capture)}”. ${error.message}`, true);
        continue;
      }
      // Kept, without what has already gone out.
      await run("readwrite", (store) => store.put(capture)).catch(() => {});
      if (later(error.status)) break;
      continue;
    }
    await run("readwrite", (store) => store.delete(capture.id));
    sent += 1;
  }
  return sent;
}
