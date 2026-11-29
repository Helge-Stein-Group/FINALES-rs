// The application shell: sign-in, navigation, routing and live updates.

import { h, s, mount } from "./lib/dom.js";
import * as api from "./lib/api.js";
import { failure, toast, choiceDialog } from "./lib/widgets.js";
import * as brand from "./lib/brand.js";
import * as outbox from "./lib/outbox.js";
import { overview } from "./views/overview.js";
import { tasks } from "./views/tasks.js";
import { processList, processDetail } from "./views/processes.js";
import { modelerView } from "./views/modeler.js";
import { instanceView } from "./views/instance.js";
import { requestList, requestDetail, requestNew } from "./views/requests.js";
import { capabilityList, capabilityDetail } from "./views/capabilities.js";
import { tenantList } from "./views/tenants.js";
import { formList, formBuilder } from "./views/forms.js";
import { admin } from "./views/admin.js";
import { capture } from "./views/capture.js";
import { tenantSheet } from "./views/tenants.js";
import { help } from "./views/help.js";

const ROUTES = [
  [/^\/$/, overview, "overview"],
  [/^\/tasks(?:\/([^/]+))?$/, tasks, "tasks"],
  [/^\/work(?:\/([^/]+))?$/, (ctx, id) => tasks(ctx, undefined, id || null), "tasks"],
  [/^\/capture$/, capture, "capture"],
  [/^\/processes$/, processList, "processes"],
  [/^\/processes\/([^/]+)$/, processDetail, "processes"],
  [/^\/modeler\/([^/]+)$/, modelerView, "processes"],
  [/^\/instances\/([^/]+)$/, instanceView, "processes"],
  [/^\/requests$/, requestList, "requests"],
  [/^\/requests\/new$/, requestNew, "requests"],
  [/^\/requests\/([^/]+)$/, requestDetail, "requests"],
  [/^\/capabilities$/, capabilityList, "capabilities"],
  [/^\/capabilities\/([^/]+)\/([^/]+)$/, capabilityDetail, "capabilities"],
  [/^\/tenants$/, tenantList, "tenants"],
  [/^\/tenants\/([^/]+)$/, tenantSheet, "tenants"],
  [/^\/forms$/, formList, "forms"],
  [/^\/forms\/([^/]+)$/, formBuilder, "forms"],
  [/^\/admin$/, admin, "admin", (who) => who.is_admin],
  [/^\/account$/, admin, "account"],
  [/^\/help(?:\/([^/]+))?(?:\/([^/]+))?$/, help, "help"],
];

const NAV = [
  ["overview", "#/", "Overview"],
  ["tasks", "#/tasks", "Tasks"],
  ["capture", "#/capture", "Capture"],
  ["processes", "#/processes", "Processes"],
  ["requests", "#/requests", "Requests"],
  ["capabilities", "#/capabilities", "Capabilities"],
  ["tenants", "#/tenants", "Tenants"],
  ["forms", "#/forms", "Forms"],
  ["admin", "#/admin", "Admin"],
  ["help", "#/help", "Help"],
];

const root = document.getElementById("app");
let user = null;
let stopWatching = null;
let listeners = [];
let leavers = [];
let navLinks = new Map();
let taskCount = null;
let generation = 0;

let installPrompt = null;
let reachable = true;

/** The mark and name of this installation: its own, or the default. */
function wordmark(attrs = {}) {
  const b = brand.current();
  return h("a.wordmark", { href: "#/", ...attrs }, b.logo ? h("img.brandmark", { src: b.logo, alt: "" }) : logo(), b.name);
}

function logo() {
  return s("svg", { viewBox: "0 0 32 32", "aria-hidden": "true" },
    s("path", { d: "M12.5 5h7M13.8 5v8.2L7.6 23.4a1.6 1.6 0 001.4 2.4h14a1.6 1.6 0 001.4-2.4L18.2 13.2V5", fill: "none", stroke: "currentColor", "stroke-width": "2.2", "stroke-linecap": "round", "stroke-linejoin": "round" }),
    s("circle", { cx: 16, cy: 20.5, r: 2.2, fill: "currentColor" }));
}

function signInView(message) {
  const error = h("div.notice.bad", { role: "alert", hidden: !message }, message || "");
  const name = h("input", { type: "text", name: "username", autocomplete: "username", required: true, autofocus: true });
  const password = h("input", { type: "password", name: "password", autocomplete: "current-password", required: true });
  const button = h("button.primary", { type: "submit" }, "Sign in");
  // An installed app is somebody's own device more often than not.
  const installed = window.matchMedia("(display-mode: standalone)").matches;
  const stay = h("input", { type: "checkbox", name: "stay", checked: installed });
  const form = h("form", h("label.field", h("span.label", "User name"), name), h("label.field", h("span.label", "Password"), password),
    h("label.choice", stay, h("span", "Stay signed in ", h("span.muted.small", "(one day)"))),
    error, h("div", button));
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    button.disabled = true;
    try {
      await api.signIn(name.value.trim(), password.value, stay.checked);
      await start();
    } catch (failed) {
      error.textContent = failed.message;
      error.hidden = false;
      password.select();
    } finally {
      button.disabled = false;
    }
  });
  const b = brand.current();
  document.title = `Sign in to ${b.name}`;
  mount(root, h("div.signin",
    h("div", wordmark(), h("p.muted", b.tagline)),
    h("h1", "Sign in"), form,
    b.notice ? h("p.muted.small.prose", b.notice) : null));
  name.focus();
}

function shell() {
  navLinks = new Map();
  taskCount = h("span.count", { hidden: true });
  const links = NAV.filter(([key]) => key !== "admin" || user.is_admin).map(([key, href, label]) => {
    const link = h("a", { href }, label, key === "tasks" ? taskCount : null);
    navLinks.set(key, link);
    return link;
  });
  const out = h("button.quiet", { type: "button", onclick: () => leave() }, "Sign out");
  // Offered by the browser when the interface can be installed as an app.
  const install = h("button.quiet", { type: "button", id: "install", hidden: !installPrompt, onclick: async () => {
    if (!installPrompt) return;
    installPrompt.prompt();
    await installPrompt.userChoice.catch(() => null);
    installPrompt = null;
    install.hidden = true;
  } }, "Install");
  const view = h("main", { id: "view" });
  mount(root,
    h("header.topbar",
      wordmark({ "aria-label": `${brand.current().name}, overview` }),
      h("nav.mainnav", { "aria-label": "Main" }, links),
      h("div.account", install, h("a.who", { href: user.is_admin ? "#/admin" : "#/account", title: "Account" }, user.username), out)),
    h("div.offline", { id: "offline", role: "status", hidden: reachable },
      h("strong", "The server cannot be reached. "), "Captures are kept on this device and sent later. ", h("a", { href: "#/capture" }, "Capture")),
    view);
  return view;
}

/** Signs out, after asking what to do with captures that still wait. */
async function leave() {
  const waiting = (await outbox.waiting()).length;
  if (waiting) {
    const choice = await choiceDialog(waiting === 1 ? "1 capture is not sent yet" : `${waiting} captures are not sent yet`,
      "Kept captures are sent when you sign in on this device again.",
      [{ label: "Discard", value: "discard", class: "danger" }, { label: "Keep on this device", value: "keep", class: "primary" }]);
    if (!choice) return;
    if (choice === "discard") await outbox.discard();
  }
  api.signOut();
  stop();
  signInView();
}

/** A route parameter as text, or null when it could not name one thing. */
function routeParameter(raw) {
  try {
    const value = decodeURIComponent(raw);
    return /[/?#\\\u0000-\u001f\u007f]/.test(value) || value === "." || value === ".." ? null : value;
  } catch {
    return null;
  }
}

/** Called when the server stops or starts answering. */
function setReachable(now) {
  if (now === reachable) return;
  reachable = now;
  const bar = document.getElementById("offline");
  if (bar) bar.hidden = now;
  if (now) {
    // Back: send what waited and show what is true now.
    outbox.flush().catch(() => {});
    refreshCounts();
    render();
  }
}

async function refreshCounts() {
  try {
    const [data, waiting] = await Promise.all([api.get("/api/v1/overview"), api.get("/api/v1/work")]);
    const open = data.counts.tasks_mine + data.counts.tasks_available + waiting.filter((w) => w.state !== "taken").length;
    taskCount.textContent = String(open);
    taskCount.hidden = open === 0;
  } catch {
    // The view itself reports problems.
  }
}

function parseHash() {
  const raw = location.hash.replace(/^#/, "") || "/";
  const [path, query = ""] = raw.split("?");
  return { path: path || "/", query: Object.fromEntries(new URLSearchParams(query)) };
}

async function render() {
  if (!user) return;
  generation += 1;
  const mine = generation;
  const { path, query } = parseHash();
  for (const leave of leavers) leave();
  leavers = [];
  listeners = [];
  const view = document.getElementById("view");
  let match = ROUTES.map(([pattern, build, section, allowed]) => [pattern.exec(path), build, section, allowed]).find(([m]) => m);
  if (match && match[3] && !match[3](user)) match = null;
  const params = match ? match[0].slice(1).map((p) => (p === undefined ? undefined : routeParameter(p))) : [];
  if (params.includes(null)) match = null;
  for (const [key, link] of navLinks) {
    if (match && match[2] === key) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  }
  view.className = "";
  if (!match) {
    mount(view, h("div.empty", h("strong", "Page not found"), h("a", { href: "#/" }, "Go to overview")));
    return;
  }
  const ctx = {
    user,
    query,
    wide: () => view.classList.add("wide"),
    /** Called with the changed tables whenever the server's data moves. */
    onChanges: (listener) => listeners.push(listener),
    onLeave: (leave) => leavers.push(leave),
    title: (text) => { document.title = `${text} · ${brand.current().name}`; },
    /** Redraws the top bar, after the branding changed. */
    rebrand: () => { shell(); refreshCounts(); render(); },
    go: (hash) => { location.hash = hash; },
  };
  try {
    const node = await match[1](ctx, ...params);
    if (mine !== generation) return;
    mount(view, node);
    window.scrollTo(0, 0);
  } catch (error) {
    if (mine !== generation) return;
    if (error.status === 401) return;
    mount(view, failure(error));
  }
}

function stop() {
  if (stopWatching) stopWatching();
  stopWatching = null;
  user = null;
  for (const leave of leavers) leave();
  leavers = [];
  listeners = [];
}

async function start() {
  try {
    user = await api.get("/api/v1/me");
    api.rememberUser(user);
    reachable = true;
  } catch (error) {
    // Without the network the app still opens for whoever was signed in
    // here, so that something can be captured on the spot.
    const known = error.status === 0 ? api.rememberedUser() : null;
    if (!known) {
      if (error.status !== 0) api.forget();
      signInView(error.status === 401 ? null : error.message);
      return;
    }
    user = known;
    api.rememberUser(user);
    reachable = false;
  }
  shell();
  outbox.flush().catch(() => {});
  let pending = null;
  let timer = null;
  stopWatching = api.watchChanges((topics) => {
    pending = pending === null || topics === null ? topics : [...new Set([...pending, ...topics])];
    clearTimeout(timer);
    timer = setTimeout(() => {
      const changed = pending;
      pending = null;
      refreshCounts();
      for (const listener of [...listeners]) {
        try {
          listener(changed);
        } catch (error) {
          toast(error.message, true);
        }
      }
    }, 150);
  }, setReachable);
  refreshCounts();
  await render();
}

api.onUnauthorized(() => {
  if (user) {
    stop();
    signInView("Session expired. Sign in again.");
  }
});
window.addEventListener("hashchange", render);
window.addEventListener("beforeinstallprompt", (event) => {
  event.preventDefault();
  installPrompt = event;
  const button = document.getElementById("install");
  if (button) button.hidden = false;
});
window.addEventListener("online", () => outbox.flush().catch(() => {}));
if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js").catch(() => {});

brand.load().then(() => {
  if (api.signedIn()) start();
  else signInView();
});
