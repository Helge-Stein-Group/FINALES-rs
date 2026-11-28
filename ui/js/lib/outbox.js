// Notes and files that could not be sent yet. They wait in the browser's
// own database (IndexedDB) and go out when the server can be reached
// again, so that a photo taken in a room without reception is not lost.

import { post, uploadFile } from "./api.js";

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
    files alone, attached to `target`. */
async function deliver(capture) {
  let target = capture.target;
  if (capture.text) {
    const note = await post("/api/v1/notes", { text: capture.text, target_kind: target.kind, target_id: target.id });
    target = { kind: "note", id: note.id };
  }
  for (const file of capture.files) await uploadFile(file.blob, target, { filename: file.name });
}

/**
 * Sends a capture now, or keeps it for later when the server cannot be
 * reached. Returns "sent" or "kept". Other failures are thrown.
 */
export async function send(capture) {
  try {
    await deliver(capture);
    return "sent";
  } catch (error) {
    if (error.status !== 0) throw error;
    await run("readwrite", (store) => store.add({ ...capture, kept_at: new Date().toISOString() }));
    return "kept";
  }
}

export async function waiting() {
  try {
    return (await run("readonly", (store) => store.getAll())) || [];
  } catch {
    return [];
  }
}

/** Tries to send everything that waits. Returns how many went out. */
export async function flush() {
  let sent = 0;
  for (const capture of await waiting()) {
    try {
      await deliver(capture);
    } catch (error) {
      if (error.status === 0) break; // still unreachable
      // The server refused it (the task is gone, say): keeping it would
      // only fail again, so it is dropped.
    }
    await run("readwrite", (store) => store.delete(capture.id));
    sent += 1;
  }
  return sent;
}
