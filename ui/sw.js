// Service worker: lets the interface start without the network and makes
// it installable. It keeps the files of the interface, never data: every
// call to the API goes to the server.
//
// The server puts two constants in front of this file: ASSETS, the paths
// of the interface's files, and VERSION, which changes when any of them
// does.

/* global VERSION, ASSETS */
const CACHE = `finales-shell-${VERSION}`;

self.addEventListener("install", (event) => {
  // The page is asked for as a page: "/" is also where the API answers.
  const request = (path) => (path === "/" ? new Request("/", { headers: { accept: "text/html" } }) : path);
  // One file at a time and forgiving: what fails now is fetched again
  // when it is first needed.
  event.waitUntil(caches.open(CACHE)
    .then((cache) => Promise.all(ASSETS.map((path) => cache.add(request(path)).catch(() => null))))
    .then(() => self.skipWaiting()));
});

self.addEventListener("activate", (event) => {
  event.waitUntil(caches.keys()
    .then((names) => Promise.all(names.filter((name) => name.startsWith("finales-shell-") && name !== CACHE).map((name) => caches.delete(name))))
    .then(() => self.clients.claim()));
});

self.addEventListener("fetch", (event) => {
  const request = event.request;
  const url = new URL(request.url);
  const shell = url.pathname === "/" || url.pathname.startsWith("/assets/");
  if (request.method !== "GET" || url.origin !== self.location.origin || !shell) return;
  // The page itself is a navigation; the API also answers at "/".
  if (url.pathname === "/" && request.mode !== "navigate") return;
  // Fresh from the server when it answers, from the cache when it does not.
  event.respondWith(
    fetch(request).then((response) => {
      if (response.ok) {
        const copy = response.clone();
        caches.open(CACHE).then((cache) => cache.put(request, copy));
      }
      return response;
    }).catch(() => caches.match(request, { ignoreVary: true, ignoreSearch: true }).then((cached) => cached || Response.error())));
});
