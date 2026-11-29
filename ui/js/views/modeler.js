// The modeler page: canvas, properties, problems, saving and deploying.

import { h, mount, icon } from "../lib/dom.js";
import { get, post, put } from "../lib/api.js";
import { toast, iconButton, act } from "../lib/widgets.js";
import { download } from "../lib/format.js";
import { fromXml, toXml, elementById, flowById } from "../bpmn/model.js";
import { createModeler } from "../bpmn/modeler.js";
import { createProps } from "../bpmn/props.js";

export async function modelerView(ctx, draftId) {
  ctx.wide();
  const [draft, capabilities, forms, processes] = await Promise.all([
    get(`/api/v1/models/${encodeURIComponent(draftId)}`), get("/api/v1/capabilities"), get("/api/v1/forms"), get("/api/v1/processes"),
  ]);
  ctx.title(draft.name);
  const model = fromXml(draft.xml);
  const contracts = new Map();
  const registry = {
    capabilities, forms, processes,
    async schema(quantity, method) {
      const key = `${quantity}/${method}`;
      if (!contracts.has(key)) contracts.set(key, get(`/api/v1/capabilities/${encodeURIComponent(quantity)}/${encodeURIComponent(method)}`).catch(() => null));
      return contracts.get(key);
    },
  };

  const status = h("span.muted.small", { role: "status" }, draft.deployed_version ? (draft.undeployed_changes ? `Saved. Changes since version ${draft.deployed_version} are not deployed.` : `Saved and deployed as version ${draft.deployed_version}.`) : "Saved. Not deployed.");
  const title = h("strong.modeler-title", model.name || model.id);
  const problemsList = h("ul.problems");
  const problemsCount = h("span");
  let saveTimer = null;
  let lintTimer = null;
  let saving = Promise.resolve();
  let dirty = false;
  let deployedVersion = draft.deployed_version;

  const modeler = createModeler(model, {
    onChange: () => {
      dirty = true;
      title.textContent = model.name || model.id;
      status.textContent = "Saving…";
      undo.disabled = !modeler.canUndo();
      redo.disabled = !modeler.canRedo();
      clearTimeout(saveTimer);
      saveTimer = setTimeout(save, 900);
      clearTimeout(lintTimer);
      lintTimer = setTimeout(lint, 500);
    },
    onSelect: (selection) => props.show(selection),
    onRename: () => props.focusName(),
  });
  const props = createProps(modeler, registry);

  async function save() {
    clearTimeout(saveTimer);
    if (!dirty) return saving;
    dirty = false;
    const xml = toXml(model);
    saving = saving.then(() => put(`/api/v1/models/${encodeURIComponent(draftId)}`, { xml })).then(
      () => { if (!dirty) status.textContent = deployedVersion ? `Saved. Changes since version ${deployedVersion} are not deployed.` : "Saved. Not deployed."; },
      (error) => { dirty = true; status.textContent = `Not saved: ${error.message}`; });
    return saving;
  }

  function showProblems(problems) {
    modeler.setProblems(problems);
    const errors = problems.filter((p) => p.severity === "error").length;
    problemsCount.textContent = problems.length ? `Errors: ${errors}, warnings: ${problems.length - errors}` : "No problems found";
    problemsCount.className = errors ? "error" : problems.length ? "" : "muted";
    mount(problemsList, problems.map((p) => {
      const target = p.element && (elementById(model, p.element) || flowById(model, p.element));
      const where = target ? target.name || p.element : null;
      return h("li", h("span", { class: `mark ${p.severity === "error" ? "incident" : "request"}` }, p.severity === "error" ? "Error" : "Warning"),
        h("span.grow", where ? h("button.quiet.where", { type: "button", onclick: () => modeler.select(p.element) }, where) : null, where ? ": " : "", p.message));
    }));
  }

  async function lint() {
    try {
      const answer = await post("/api/v1/models/lint", { xml: toXml(model) });
      showProblems(answer.problems || []);
    } catch {
      // Linting is advisory; deploying reports for real.
    }
  }

  async function deploy(button) {
    await act(button, async () => {
      await save();
      try {
        const deployed = await post(`/api/v1/models/${encodeURIComponent(draftId)}/deploy`);
        deployedVersion = deployed.version;
        status.textContent = `Saved and deployed as version ${deployed.version}.`;
        showProblems(deployed.problems || []);
        toast(`Deployed ${deployed.name || deployed.process_id} as version ${deployed.version}.`);
      } catch (error) {
        if (error.problems.length) showProblems(error.problems);
        throw error;
      }
    });
  }

  const undo = iconButton("undo", "Undo (Ctrl+Z)", () => modeler.undo(), { disabled: true });
  const redo = iconButton("redo", "Redo (Ctrl+Shift+Z)", () => modeler.redo(), { disabled: true });
  const toolbar = h("div.modeler-bar",
    h("a.quiet.button", { href: "#/processes" }, "Processes"), h("span.muted", "/"), title, status,
    h("div.actions", undo, redo,
      h("button", { type: "button", onclick: () => download(`${model.id}.bpmn`, toXml(model), "application/xml") }, icon("download"), "Export"),
      deployedVersion ? h("a.button", { href: `#/processes/${encodeURIComponent(model.id)}` }, "Instances") : null,
      h("button.primary", { type: "button", onclick: (e) => deploy(e.currentTarget) }, "Deploy")));

  const leave = (event) => {
    if (dirty) {
      event.preventDefault();
      event.returnValue = "";
    }
  };
  window.addEventListener("beforeunload", leave);
  ctx.onLeave(() => {
    window.removeEventListener("beforeunload", leave);
    save();
  });
  lint();

  return h("div.modeler-page",
    toolbar,
    h("div.modeler-body", modeler.node, props.node),
    h("details.modeler-problems", { open: true }, h("summary", "Problems: ", problemsCount), problemsList));
}
