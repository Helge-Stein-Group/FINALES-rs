// Talking to the server. The sign-in token lives in sessionStorage, so it
// ends with the browser tab, unless the person chose to stay signed in on
// this device: then it is kept in localStorage until it expires.

const TOKEN_KEY = "finales.token";
const USER_KEY = "finales.user";
const stores = () => [sessionStorage, localStorage];
const read = (key) => {
  for (const store of stores()) {
    try {
      const value = store.getItem(key);
      if (value) return value;
    } catch {
      // Storage can be switched off; the session then lasts as long as the page.
    }
  }
  return null;
};
let token = read(TOKEN_KEY);
let unauthorized = () => {};

/** The signed-in user as last seen, for starting without the network. */
export function rememberedUser() {
  try {
    return JSON.parse(read(USER_KEY) || "null");
  } catch {
    return null;
  }
}

/** Keeps who is signed in next to the token. */
export function rememberUser(user) {
  for (const store of stores()) {
    try {
      if (store.getItem(TOKEN_KEY)) store.setItem(USER_KEY, JSON.stringify(user));
    } catch {
      // See above.
    }
  }
}

export class ApiError extends Error {
  constructor(status, body) {
    const detail = body && body.detail !== undefined ? body.detail : body;
    super(describe(detail) || `Request failed (${status}).`);
    this.status = status;
    this.detail = detail;
    this.problems = (body && body.problems) || [];
    /** Field errors of a 422 answer: [{path: "a.b", message}] */
    this.fields = Array.isArray(detail)
      ? detail.map((d) => ({ path: (d.loc || []).slice(1).join("."), message: d.msg }))
      : [];
  }
}

function describe(detail) {
  if (typeof detail === "string") return detail;
  if (Array.isArray(detail)) {
    return detail.map((d) => {
      const where = (d.loc || []).filter((part) => part !== "body" && part !== "variables").join(".");
      return where ? `${where}: ${d.msg}` : d.msg;
    }).join("; ");
  }
  return detail ? JSON.stringify(detail) : "";
}

export function signedIn() {
  return Boolean(token);
}

export function onUnauthorized(callback) {
  unauthorized = callback;
}

export async function api(method, path, body, options = {}) {
  const headers = { accept: "application/json" };
  if (token) headers.authorization = `Bearer ${token}`;
  let payload;
  if (options.form) {
    headers["content-type"] = "application/x-www-form-urlencoded";
    payload = new URLSearchParams(options.form).toString();
  } else if (body !== undefined) {
    headers["content-type"] = "application/json";
    payload = JSON.stringify(body);
  }
  const query = options.query ? "?" + new URLSearchParams(Object.entries(options.query).filter(([, v]) => v !== undefined && v !== null && v !== "")) : "";
  let response;
  try {
    response = await fetch(path + query, { method, headers, body: payload, signal: options.signal });
  } catch (error) {
    if (error.name === "AbortError") throw error;
    throw new ApiError(0, "The server cannot be reached.");
  }
  const text = await response.text();
  let parsed = null;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {
    parsed = text;
  }
  if (response.status === 401 && !options.quiet401) {
    signOut();
    unauthorized();
  }
  if (!response.ok) throw new ApiError(response.status, parsed);
  return parsed;
}

export const get = (path, query, options) => api("GET", path, undefined, { ...options, query });
export const post = (path, body, options) => api("POST", path, body === undefined ? {} : body, options);
export const put = (path, body) => api("PUT", path, body);
export const patch = (path, body) => api("PATCH", path, body);
export const del = (path) => api("DELETE", path);

/** Fetches something that is not JSON (an attachment, an export). */
export async function getBlob(path, query) {
  const search = query ? "?" + new URLSearchParams(query) : "";
  let response;
  try {
    response = await fetch(path + search, { headers: { authorization: `Bearer ${token}` } });
  } catch {
    throw new ApiError(0, "The server cannot be reached.");
  }
  if (!response.ok) {
    let parsed = null;
    try {
      parsed = await response.json();
    } catch {
      // Not JSON; the status has to do.
    }
    throw new ApiError(response.status, parsed);
  }
  return response.blob();
}

/** Files above this size are sent in parts. */
const IN_PARTS_ABOVE = 24 * 1024 * 1024;

/** Sends a large file in parts; a part that fails is tried again from
    where the server says it is. */
async function uploadInParts(file, target, { filename, caption, onProgress }) {
  const begun = await api("POST", "/api/v1/uploads", {
    filename: filename || file.name || "file", content_type: file.type || "application/octet-stream", size: file.size,
    target_kind: target.kind || "none", target_id: target.id || "", caption: caption || null,
  });
  const place = `/api/v1/uploads/${begun.id}`;
  const part = begun.chunk_bytes || 8 * 1024 * 1024;
  let offset = 0;
  let failures = 0;
  while (offset < file.size) {
    let response = null;
    try {
      response = await fetch(`${place}?offset=${offset}`, {
        method: "PUT", headers: { authorization: `Bearer ${token}`, "content-type": "application/octet-stream" }, body: file.slice(offset, offset + part),
      });
    } catch {
      // The connection broke; ask below how far the server got.
    }
    if (response && response.ok) {
      offset = (await response.json()).offset;
      failures = 0;
      if (onProgress) onProgress(offset, file.size);
      continue;
    }
    failures += 1;
    if (failures > 5 || (response && response.status !== 409)) {
      if (!response) throw new ApiError(0, "The server cannot be reached.");
      throw new ApiError(response.status, await response.json().catch(() => null));
    }
    await new Promise((resolve) => setTimeout(resolve, 300 * failures));
    offset = (await api("GET", place)).offset;
  }
  return api("POST", `${place}/finish`, {});
}

/** Uploads a File or Blob as an attachment of `target` ({kind, id}).
    `onProgress(sent, size)` is called for large files. */
export async function uploadFile(file, target, { filename, caption, onProgress } = {}) {
  if (file.size > IN_PARTS_ABOVE) return uploadInParts(file, target, { filename, caption, onProgress });
  const query = new URLSearchParams({ target_kind: target.kind || "none", target_id: target.id || "", filename: filename || file.name || "file" });
  if (caption) query.set("caption", caption);
  let response;
  try {
    response = await fetch(`/api/v1/attachments?${query}`, {
      method: "POST",
      headers: { authorization: `Bearer ${token}`, "content-type": file.type || "application/octet-stream" },
      body: file,
    });
  } catch {
    throw new ApiError(0, "The server cannot be reached.");
  }
  const parsed = await response.json().catch(() => null);
  if (!response.ok) throw new ApiError(response.status, parsed);
  return parsed;
}

export async function signIn(username, password, stay = false) {
  const answer = await api("POST", "/user_management/authenticate", undefined, {
    form: { grant_type: "password", username, password },
    quiet401: true,
  });
  token = answer.access_token;
  try {
    (stay ? localStorage : sessionStorage).setItem(TOKEN_KEY, token);
  } catch {
    // Without storage the session lasts as long as the page.
  }
}

export function signOut() {
  token = null;
  for (const store of stores()) {
    try {
      store.removeItem(TOKEN_KEY);
      store.removeItem(USER_KEY);
    } catch {
      // Nothing was stored.
    }
  }
}

/** Calls `listener(topics)` whenever something changes on the server;
    `topics` is a list of table names, or null for "reload everything".
    Returns a function that stops listening. */
export function watchChanges(listener, onReachable = () => {}) {
  const controller = new AbortController();
  let since = null;
  (async () => {
    while (!controller.signal.aborted && token) {
      try {
        const answer = await api("GET", "/api/v1/changes", undefined, {
          query: since === null ? { wait: 0 } : { since, wait: 25 },
          signal: controller.signal,
          quiet401: true,
        });
        onReachable(true);
        const first = since === null;
        const moved = answer.seq !== since;
        since = answer.seq;
        if (!first && moved) listener(answer.topics);
      } catch (error) {
        if (controller.signal.aborted) return;
        if (error.status === 401) {
          // The token has run out while the page was open or away.
          signOut();
          unauthorized();
          return;
        }
        if (error.status === 0) onReachable(false);
        await new Promise((resolve) => setTimeout(resolve, 3000));
      }
    }
  })();
  return () => controller.abort();
}
