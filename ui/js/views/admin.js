// Accounts and the server.

import { h, mount, icon } from "../lib/dom.js";
import { get, post, patch, put, renewToken } from "../lib/api.js";
import { pageHead, table, mark, toast, formDialog, field, act, exportForNomad } from "../lib/widgets.js";
import * as brand from "../lib/brand.js";
import { when } from "../lib/format.js";

const groupsOf = (text) => text.split(",").map((g) => g.trim()).filter(Boolean);

async function addUser() {
  const name = h("input", { type: "text", required: true, autocomplete: "off" });
  const password = h("input", { type: "password", required: true, minlength: "8", autocomplete: "new-password" });
  const groups = h("input", { type: "text", placeholder: "lab, purchasing" });
  return formDialog({
    title: "Add user", submitLabel: "Add user",
    body: h("div.stack-s", field("User name", name), field("Password", password, { hint: "At least 8 characters, 10 for administrators." }),
      field("Groups", groups, { hint: "Comma-separated. Members of “admin” are administrators." })),
    submit: async () => post("/api/v1/users", { username: name.value.trim(), password: password.value, usergroups: groupsOf(groups.value) }),
  });
}

async function editUser(user) {
  const groups = h("input", { type: "text", value: user.usergroups.join(", ") });
  const password = h("input", { type: "password", minlength: "8", autocomplete: "new-password" });
  return formDialog({
    title: `Edit ${user.username}`, submitLabel: "Save",
    body: h("div.stack-s", field("Groups", groups), field("New password", password, { hint: "Leave empty to keep the current password." })),
    submit: async () => patch(`/api/v1/users/${encodeURIComponent(user.username)}`, { usergroups: groupsOf(groups.value), ...(password.value ? { password: password.value } : {}) }),
  });
}

function ownPassword() {
  const current = h("input", { type: "password", required: true, autocomplete: "current-password" });
  const next = h("input", { type: "password", required: true, minlength: "8", autocomplete: "new-password" });
  const problem = h("div.notice.bad", { role: "alert", hidden: true });
  const button = h("button", { type: "submit" }, "Change password");
  const form = h("form.stack-s.narrow", field("Current password", current), field("New password", next, { hint: "At least 8 characters, 10 for administrators." }), problem, h("div", button));
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    problem.hidden = true;
    button.disabled = true;
    try {
      const answer = await post("/api/v1/me/password", { current: current.value, new: next.value });
      renewToken(answer && answer.access_token);
      form.reset();
      toast("Password changed.");
    } catch (error) {
      problem.textContent = error.message;
      problem.hidden = false;
    } finally {
      button.disabled = false;
    }
  });
  return form;
}

/** The form in which an administrator sets name, mark, colour and texts. */
function branding(ctx) {
  const now = brand.current();
  const name = h("input", { type: "text", value: now.name, maxlength: "40" });
  const tagline = h("input", { type: "text", value: now.tagline, maxlength: "160" });
  const notice = h("textarea", { rows: 2, value: now.notice, maxlength: "400", placeholder: "Contact, terms of use, …" });
  const own = h("input", { type: "checkbox", checked: Boolean(now.accent) });
  const accent = h("input", { type: "color", value: now.accent || "#1f4fb5", disabled: !now.accent });
  const verdict = h("span.small");
  let logo = now.logo;
  const preview = h("div.logo-preview");
  const file = h("input", { type: "file", accept: "image/png,image/jpeg,image/webp,image/svg+xml" });
  const judge = () => {
    accent.disabled = !own.checked;
    if (!own.checked) { verdict.textContent = ""; return; }
    // Links and marks use the accent on the page's light background.
    const ratio = brand.contrast(accent.value, "#f5f7fa");
    verdict.textContent = ratio >= 4.5 ? `Contrast ${ratio.toFixed(1)}: good.` : `Contrast ${ratio.toFixed(1)} is too low (4.5 recommended). Pick a darker colour.`;
    verdict.className = ratio >= 4.5 ? "small muted" : "small error";
  };
  const drawLogo = () => mount(preview, logo ? [h("img.brandmark.large", { src: logo, alt: "Logo" }), h("button.quiet", { type: "button", onclick: () => { logo = null; drawLogo(); } }, "Remove")] : h("span.muted.small", "Default logo."));
  file.addEventListener("change", () => {
    const picked = file.files[0];
    if (!picked) return;
    if (picked.size > 200 * 1024) { toast("The logo must be under 200 kB.", true); file.value = ""; return; }
    const reader = new FileReader();
    reader.onload = () => { logo = String(reader.result).replace(/^data:([^;,]+)[^,]*,/, "data:$1;base64,"); drawLogo(); };
    reader.readAsDataURL(picked);
  });
  own.addEventListener("change", judge);
  accent.addEventListener("input", judge);
  judge();
  drawLogo();
  // For an Android app built around this site (a Trusted Web Activity).
  const androidPackage = h("input", { type: "text", class: "mono", value: now.android_package || "", placeholder: "org.example.lab", spellcheck: "false" });
  const androidPrints = h("textarea.code", { rows: 2, value: (now.android_fingerprints || []).join("\n"), placeholder: "AB:CD:… (SHA-256)", spellcheck: "false" });
  const problem = h("div.notice.bad", { role: "alert", hidden: true });
  const save = h("button.primary", { type: "submit" }, "Save branding");
  const form = h("form.stack-s.narrow",
    field("Name", name, { hint: "Shown in the top bar and the browser tab." }),
    field("Tagline", tagline),
    field("Sign-in notice", notice),
    h("div.field", h("div.label", "Accent colour"), h("label.choice", own, "Custom colour"), h("div.inline", accent, verdict)),
    h("div.field", h("div.label", "Logo"), file, h("div.hint", "Square PNG, JPEG, WebP or SVG, under 200 kB."), preview),
    h("details.terms", { open: Boolean(now.android_package) }, h("summary", "Android app"),
      h("p.muted.small", "Only needed when this site is packaged as an Android app (see docs/clients.md)."),
      field("Package name", androidPackage),
      field("Certificate fingerprints", androidPrints, { hint: "One per line." })),
    problem, h("div.actions", save, h("button.quiet", { type: "button", onclick: (e) => act(e.currentTarget, async () => {
      brand.apply(await put("/api/v1/branding", {}));
      toast("Branding reset.");
      ctx.rebrand();
    }) }, "Reset to defaults")));
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    problem.hidden = true;
    await act(save, async () => {
      try {
        brand.apply(await put("/api/v1/branding", {
          name: name.value, tagline: tagline.value, notice: notice.value, accent: own.checked ? accent.value : "", logo: logo || "",
          android_package: androidPackage.value.trim(), android_fingerprints: androidPrints.value.split(/\s+/).filter(Boolean),
        }));
        toast("Branding saved.");
        ctx.rebrand();
      } catch (error) {
        problem.textContent = error.message;
        problem.hidden = false;
      }
    });
  });
  return form;
}

export async function admin(ctx) {
  ctx.title(ctx.user.is_admin ? "Admin" : "Account");
  const users = h("section");
  const loadUsers = async () => {
    if (!ctx.user.is_admin) return;
    const rows = await get("/api/v1/users");
    mount(users,
      h("div.sectionhead", h("h2", "Users"), h("button", { type: "button", onclick: async () => { if (await addUser()) { toast("User added."); loadUsers(); } } }, icon("plus"), "Add user")),
      table([
        { label: "User", cell: (u) => h("strong", u.username) },
        { label: "Groups", cell: (u) => (u.usergroups.length ? u.usergroups.join(", ") : h("span.muted", "none")) },
        { label: "State", cell: (u) => (u.active ? mark("resolved", "active") : mark("retracted", "disabled")) },
        { label: "Created", cell: (u) => h("span.when", when(u.created_at)) },
        { label: "", cell: (u) => h("div.actions",
          h("button.quiet", { type: "button", onclick: async () => { if (await editUser(u)) { toast("Saved."); loadUsers(); } } }, "Edit"),
          u.username === ctx.user.username ? null : h("button.quiet", { type: "button", onclick: (e) => act(e.target, async () => { await patch(`/api/v1/users/${encodeURIComponent(u.username)}`, { active: !u.active }); loadUsers(); }) }, u.active ? "Disable" : "Enable")) },
      ], rows));
  };
  await loadUsers();
  const info = ctx.user.is_admin ? await get("/api/v1/admin/info") : null;
  return h("div.stack",
    pageHead(ctx.user.is_admin ? "Admin" : "Account", ctx.user.is_admin ? "Users, branding and server status." : `Signed in as ${ctx.user.username}.`),
    ctx.user.is_admin ? users : null,
    h("section", h("div.sectionhead", h("h2", "Password")), ownPassword()),
    h("section", h("div.sectionhead", h("h2", "Install as app")),
      h("p.prose", "Chrome or Edge: use “Install” in the top bar or the browser menu. Safari on iPhone or iPad: Share, then “Add to Home Screen”. Requires HTTPS or localhost."),
      h("p.prose.muted", "Captures made offline are kept on the device and sent later.")),
    ctx.user.is_admin ? h("section", h("div.sectionhead", h("h2", "Branding")), branding(ctx)) : null,
    ctx.user.is_admin ? h("section", h("div.sectionhead", h("h2", "Export")),
      h("p.prose", "All requests, results, processes, instances, tasks, notes and files as one NOMAD upload."),
      h("p", h("button", { type: "button", onclick: (e) => act(e.currentTarget, () => exportForNomad({ all: "true" })) }, "Export everything for NOMAD"))) : null,
    info ? h("section", h("div.sectionhead", h("h2", "Server")),
      h("dl.facts",
        h("dt", "Version"), h("dd", `finales-rs ${info.version}`),
        h("dt", "Started"), h("dd", when(info.started)),
        h("dt", "Data directory"), h("dd", info.data_dir || "In memory only (lost on restart)"),
        h("dt", "Result validation"), h("dd", { strict: "Strict: must match the output schema", warn: "Warn: mismatches are stored with a note", off: "Off: not checked" }[info.result_validation]),
        h("dt", "Session length"), h("dd", `${Math.round(info.token_minutes / 60)} hours`),
        h("dt", "Database dump"), h("dd", info.dump_enabled ? "Enabled (key required)" : "Disabled (no key configured)"),
        h("dt", "Records"), h("dd", Object.entries(info.counts).map(([name, n]) => `${n} ${name}`).join(", ")),
        h("dt", "HTTP API"), h("dd", h("a", { href: "/docs", target: "_blank", rel: "noopener" }, "API reference")))) : null);
}
