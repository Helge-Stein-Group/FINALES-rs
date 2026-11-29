// The process model the modeler edits, and its BPMN 2.0 XML form.
//
// The XML is what Camunda Modeler writes for Camunda 8 (Zeebe extension
// elements), restricted to what finales-rs executes. `toXml` is a plain
// string builder so that scripts can use it outside a browser; `fromXml`
// needs a DOMParser.

export const NS = {
  bpmn: "http://www.omg.org/spec/BPMN/20100524/MODEL",
  bpmndi: "http://www.omg.org/spec/BPMN/20100524/DI",
  dc: "http://www.omg.org/spec/DD/20100524/DC",
  di: "http://www.omg.org/spec/DD/20100524/DI",
  zeebe: "http://camunda.org/schema/zeebe/1.0",
  xsi: "http://www.w3.org/2001/XMLSchema-instance",
};

export const CAPABILITY_PREFIX = "finales:";
export const JOB_REQUEST = "finales.request";
export const JOB_RESULT = "finales.result";
export const JOB_SCHEDULE = "finales.schedule";
/** Task headers that set the terms of a capability request, in file order. */
export const TERM_KEYS = ["priority", "budget", "currency", "allocation", "award", "offersFor", "neededBy", "qos"];
/** Task headers of a schedule step, in file order. */
export const SCHEDULE_KEYS = ["resource", "bookedFrom", "bookedUntil", "expectedAt", "bookingRef", "note"];

/** What can be drawn. `type` is the BPMN element; the rest sets it apart. */
export const KINDS = {
  start: { type: "startEvent", label: "Start", hint: "Started manually or through the API" },
  capabilityStart: { type: "startEvent", trigger: "capability", label: "Capability requested", hint: "Started by a request; the process provides the capability" },
  messageStart: { type: "startEvent", trigger: "message", label: "Message received", hint: "Started by a published message" },
  userTask: { type: "userTask", label: "User task", hint: "A form completed by a person" },
  request: { type: "serviceTask", impl: "request", label: "Capability request", hint: "Requests a quantity and waits for the result" },
  schedule: { type: "serviceTask", impl: "schedule", label: "Record schedule", hint: "Records the booking and expected result time on the request" },
  script: { type: "scriptTask", label: "Calculation", hint: "Stores a FEEL expression in a variable" },
  call: { type: "callActivity", label: "Call process", hint: "Runs another deployed process" },
  task: { type: "task", label: "Task", hint: "A step without behaviour" },
  exclusive: { type: "exclusiveGateway", label: "Decision", hint: "One path, by condition" },
  parallel: { type: "parallelGateway", label: "Parallel", hint: "All paths at once; joins wait for all" },
  timer: { type: "intermediateCatchEvent", trigger: "timer", label: "Wait", hint: "Waits for a duration or a date" },
  message: { type: "intermediateCatchEvent", trigger: "message", label: "Wait for message", hint: "Waits for a published message" },
  boundaryTimer: { type: "boundaryEvent", trigger: "timer", label: "Timeout", hint: "Attached to a waiting step" },
  end: { type: "endEvent", label: "End", hint: "Ends this path" },
  reply: { type: "endEvent", trigger: "reply", label: "Post result", hint: "Ends by posting the result of the provided capability" },
  terminate: { type: "endEvent", trigger: "terminate", label: "Terminate", hint: "Ends the whole instance" },
};

const EVENTS = ["startEvent", "endEvent", "intermediateCatchEvent", "intermediateThrowEvent", "boundaryEvent"];
const GATEWAYS = ["exclusiveGateway", "parallelGateway", "inclusiveGateway", "eventBasedGateway", "complexGateway"];
const ACTIVITIES = ["task", "manualTask", "userTask", "serviceTask", "sendTask", "receiveTask", "scriptTask", "businessRuleTask", "callActivity", "subProcess"];

export function family(type) {
  if (EVENTS.includes(type)) return "event";
  if (GATEWAYS.includes(type)) return "gateway";
  return "activity";
}

const SIZE = { event: [36, 36], gateway: [50, 50], activity: [120, 80] };

/** The palette entry an element corresponds to, or null if it is something
    the modeler does not offer (it is still drawn and kept). */
export function kindOf(el) {
  for (const [key, kind] of Object.entries(KINDS)) {
    if (kind.type === el.type && (kind.trigger || null) === (el.trigger || null) && (kind.impl || null) === (el.impl || null)) return key;
  }
  if (el.type === "sendTask" && el.impl === "request") return "request";
  return null;
}

export function describe(el) {
  const kind = kindOf(el);
  if (kind) return KINDS[kind].label;
  return el.type.replace(/([A-Z])/g, " $1").toLowerCase().replace(/^./, (c) => c.toUpperCase());
}

let counter = 0;
export function newId(prefix) {
  counter += 1;
  const random = Math.floor(Math.random() * 36 ** 5).toString(36).padStart(5, "0");
  return `${prefix}_${random}${(counter % 36).toString(36)}`;
}

export function emptyModel(id = "process", name = "New process") {
  return { id, name, executable: true, elements: [], flows: [] };
}

/** A new element of palette kind `kind`, centred on (cx, cy). */
export function newElement(kind, cx, cy) {
  const spec = KINDS[kind];
  const group = family(spec.type);
  const [w, h] = SIZE[group];
  const prefix = group === "event" ? "Event" : group === "gateway" ? "Gateway" : "Activity";
  const el = { id: newId(prefix), type: spec.type, name: "", x: Math.round(cx - w / 2), y: Math.round(cy - h / 2), w, h, inputs: [], outputs: [] };
  if (spec.trigger) el.trigger = spec.trigger;
  if (spec.impl) el.impl = spec.impl;
  if (kind === "request") Object.assign(el, { quantity: "", methods: [], resultVariable: "", terms: {} });
  if (kind === "schedule") el.schedule = {};
  if (kind === "capabilityStart") Object.assign(el, { quantity: "", method: "" });
  if (el.trigger === "timer") Object.assign(el, { timerKind: "duration", timerValue: "PT1H" });
  if (kind === "boundaryTimer") el.interrupting = true;
  if (el.trigger === "message") el.messageName = "";
  return el;
}

export const elementById = (model, id) => model.elements.find((e) => e.id === id) || null;
export const flowById = (model, id) => model.flows.find((f) => f.id === id) || null;
export const incoming = (model, id) => model.flows.filter((f) => f.target === id);
export const outgoing = (model, id) => model.flows.filter((f) => f.source === id);

/** The capability a process provides, if it has a capability start. */
export function provided(model) {
  const start = model.elements.find((e) => e.type === "startEvent" && e.trigger === "capability" && e.quantity && e.method);
  return start ? { quantity: start.quantity, method: start.method } : null;
}

// ------------------------------------------------------------- geometry

const centre = (b) => ({ x: b.x + b.w / 2, y: b.y + b.h / 2 });

/** Orthogonal waypoints for a flow from `a` to `b` (element bounds). */
export function route(a, b) {
  const ca = centre(a);
  const cb = centre(b);
  const right = a.x + a.w;
  const bottom = a.y + a.h;
  const pts = [];
  const aGateway = family(a.type) === "gateway";
  const bGateway = family(b.type) === "gateway";
  const overlapX = Math.min(right, b.x + b.w) - Math.max(a.x, b.x) > 10;
  const dy = cb.y - ca.y;
  if (a.type === "boundaryEvent") {
    // A timeout leaves downwards (or upwards when its target is above).
    const down = cb.y >= ca.y;
    const startY = down ? bottom : a.y;
    if (b.x > ca.x + 10) pts.push([ca.x, startY], [ca.x, cb.y], [b.x, cb.y]);
    else pts.push([ca.x, startY], [ca.x, down ? b.y : b.y + b.h]);
  } else if (b.x >= right + 16) {
    // Forwards.
    if (Math.abs(dy) < 2) pts.push([right, ca.y], [b.x, cb.y]);
    else if (aGateway && Math.abs(dy) > a.h / 2) pts.push([ca.x, dy > 0 ? bottom : a.y], [ca.x, cb.y], [b.x, cb.y]);
    else if (bGateway && Math.abs(dy) > b.h / 2) pts.push([right, ca.y], [cb.x, ca.y], [cb.x, dy > 0 ? b.y : b.y + b.h]);
    else {
      const mid = Math.round((right + b.x) / 2);
      pts.push([right, ca.y], [mid, ca.y], [mid, cb.y], [b.x, cb.y]);
    }
  } else if (overlapX && Math.abs(dy) > 2) {
    // Straight down or up.
    const x = Math.round((Math.max(a.x, b.x) + Math.min(right, b.x + b.w)) / 2);
    pts.push(dy > 0 ? [x, bottom] : [x, a.y], dy > 0 ? [x, b.y] : [x, b.y + b.h]);
  } else {
    // Backwards: loop around underneath.
    const low = Math.max(bottom, b.y + b.h) + 36;
    pts.push([ca.x, bottom], [ca.x, low], [cb.x, low], [cb.x, b.y + b.h]);
  }
  return pts.map(([x, y]) => ({ x: Math.round(x), y: Math.round(y) }));
}

export function reroute(model, flow) {
  const a = elementById(model, flow.source);
  const b = elementById(model, flow.target);
  if (a && b) flow.waypoints = route(a, b);
}

/** The bounding box of everything in the model. */
export function extent(model) {
  const xs = [];
  const ys = [];
  for (const e of model.elements) {
    xs.push(e.x, e.x + e.w);
    ys.push(e.y - (family(e.type) === "activity" ? 0 : 0), e.y + e.h + (family(e.type) === "activity" ? 0 : 22));
  }
  for (const f of model.flows) for (const p of f.waypoints || []) { xs.push(p.x); ys.push(p.y); }
  if (!xs.length) return { x: 0, y: 0, w: 600, h: 300 };
  const x = Math.min(...xs);
  const y = Math.min(...ys);
  return { x, y, w: Math.max(...xs) - x, h: Math.max(...ys) - y };
}

// ------------------------------------------------------------------ XML

const esc = (text) => String(text).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/\n/g, "&#10;");

function attrs(pairs) {
  return Object.entries(pairs).filter(([, v]) => v !== undefined && v !== null && v !== "").map(([k, v]) => ` ${k}="${esc(v)}"`).join("");
}

function mappings(el) {
  const rows = [
    ...(el.inputs || []).filter((m) => m.target).map((m) => `<zeebe:input${attrs({ source: m.source, target: m.target })} />`),
    ...(el.outputs || []).filter((m) => m.target).map((m) => `<zeebe:output${attrs({ source: m.source, target: m.target })} />`),
  ];
  return rows.length ? [`<zeebe:ioMapping>`, ...rows.map((r) => "  " + r), `</zeebe:ioMapping>`] : [];
}

function extensions(el) {
  const out = [];
  if (el.type === "userTask") {
    if (el.formId) out.push(`<zeebe:formDefinition${attrs({ formId: el.formId })} />`);
    else if (el.formKey) out.push(`<zeebe:formDefinition${attrs({ formKey: el.formKey })} />`);
    if (el.assignee || el.candidateGroups || el.candidateUsers) {
      out.push(`<zeebe:assignmentDefinition${attrs({ assignee: el.assignee, candidateGroups: el.candidateGroups, candidateUsers: el.candidateUsers })} />`);
    }
    if (el.dueDate) out.push(`<zeebe:taskSchedule${attrs({ dueDate: el.dueDate })} />`);
  }
  if (el.type === "startEvent" && el.formId) out.push(`<zeebe:formDefinition${attrs({ formId: el.formId })} />`);
  const jobType = el.impl === "request" ? JOB_REQUEST : el.impl === "schedule" ? JOB_SCHEDULE : el.impl === "reply" || el.trigger === "reply" ? JOB_RESULT : el.jobType;
  if (jobType) {
    out.push(`<zeebe:taskDefinition${attrs({ type: jobType })} />`);
    const headers = [...(el.headers || [])];
    const named = (values, keys) => keys.filter((key) => String((values || {})[key] ?? "").trim()).map((key) => ({ key, value: String(values[key]).trim() }));
    if (el.impl === "request") {
      headers.unshift(
        { key: "quantity", value: el.quantity || "" },
        { key: "methods", value: (el.methods || []).join(", ") },
        ...(el.resultVariable ? [{ key: "resultVariable", value: el.resultVariable }] : []),
        ...named(el.terms, TERM_KEYS),
      );
    }
    if (el.impl === "schedule") headers.unshift(...named(el.schedule, SCHEDULE_KEYS));
    if (headers.length) {
      out.push(`<zeebe:taskHeaders>`, ...headers.map((hd) => `  <zeebe:header${attrs({ key: hd.key })} value="${esc(hd.value)}" />`), `</zeebe:taskHeaders>`);
    }
  }
  if (el.type === "scriptTask" && (el.expression || el.resultVariable)) {
    out.push(`<zeebe:script${attrs({ expression: el.expression, resultVariable: el.resultVariable })} />`);
  }
  if (el.type === "callActivity") {
    out.push(`<zeebe:calledElement${attrs({
      processId: el.processId || "",
      propagateAllChildVariables: el.propagateAllChildVariables === false ? "false" : undefined,
      propagateAllParentVariables: el.propagateAllParentVariables === false ? "false" : undefined,
    })} />`);
  }
  out.push(...mappings(el));
  return out;
}

function eventDefinition(el, messageIds) {
  if (el.trigger === "timer") {
    const tag = { duration: "timeDuration", date: "timeDate", cycle: "timeCycle" }[el.timerKind || "duration"];
    return [`<bpmn:timerEventDefinition${attrs({ id: `${el.id}_timer` })}>`,
      `  <bpmn:${tag} xsi:type="bpmn:tFormalExpression">${esc(el.timerValue || "")}</bpmn:${tag}>`, `</bpmn:timerEventDefinition>`];
  }
  if (el.trigger === "message" || el.trigger === "capability") {
    return [`<bpmn:messageEventDefinition${attrs({ id: `${el.id}_message`, messageRef: messageIds.get(messageKey(el)) })} />`];
  }
  if (el.trigger === "reply") return [`<bpmn:messageEventDefinition${attrs({ id: `${el.id}_message` })} />`];
  if (el.trigger === "terminate") return [`<bpmn:terminateEventDefinition${attrs({ id: `${el.id}_terminate` })} />`];
  if (el.trigger) return [`<bpmn:${el.trigger}EventDefinition />`];
  return [];
}

function messageName(el) {
  if (el.trigger === "capability") return `${CAPABILITY_PREFIX}${el.quantity || ""}/${el.method || ""}`;
  return el.messageName || "";
}

const messageKey = (el) => `${messageName(el)}\u0000${el.correlationKey || ""}`;

function multiInstance(el) {
  const m = el.multi;
  if (!m) return [];
  const loop = `<zeebe:loopCharacteristics${attrs({ inputCollection: m.inputCollection, inputElement: m.inputElement, outputCollection: m.outputCollection, outputElement: m.outputElement })} />`;
  return [
    `<bpmn:multiInstanceLoopCharacteristics${attrs({ isSequential: m.sequential ? "true" : undefined })}>`,
    `  <bpmn:extensionElements>`, `    ${loop}`, `  </bpmn:extensionElements>`,
    ...(m.completionCondition ? [`  <bpmn:completionCondition xsi:type="bpmn:tFormalExpression">${esc(m.completionCondition)}</bpmn:completionCondition>`] : []),
    `</bpmn:multiInstanceLoopCharacteristics>`,
  ];
}

/** The model as a BPMN 2.0 document. */
export function toXml(model) {
  const lines = [];
  const push = (depth, ...rows) => rows.forEach((row) => lines.push("  ".repeat(depth) + row));

  const messageIds = new Map();
  const messages = [];
  for (const el of model.elements) {
    if (el.trigger !== "message" && el.trigger !== "capability") continue;
    const key = messageKey(el);
    if (!messageIds.has(key)) {
      const id = `Message_${messageIds.size + 1}`;
      messageIds.set(key, id);
      messages.push({ id, name: messageName(el), correlationKey: el.type === "startEvent" ? "" : el.correlationKey || "" });
    }
  }

  push(0, `<?xml version="1.0" encoding="UTF-8"?>`);
  push(0, `<bpmn:definitions xmlns:bpmn="${NS.bpmn}" xmlns:bpmndi="${NS.bpmndi}" xmlns:dc="${NS.dc}" xmlns:di="${NS.di}" xmlns:zeebe="${NS.zeebe}" xmlns:xsi="${NS.xsi}" id="Definitions_1" targetNamespace="http://bpmn.io/schema/bpmn" exporter="finales-rs" exporterVersion="0.2.0">`);
  for (const message of messages) {
    if (message.correlationKey) {
      push(1, `<bpmn:message${attrs({ id: message.id, name: message.name })}>`, `  <bpmn:extensionElements>`,
        `    <zeebe:subscription${attrs({ correlationKey: message.correlationKey })} />`, `  </bpmn:extensionElements>`, `</bpmn:message>`);
    } else {
      push(1, `<bpmn:message${attrs({ id: message.id })} name="${esc(message.name)}" />`);
    }
  }
  push(1, `<bpmn:process${attrs({ id: model.id, name: model.name })} isExecutable="${model.executable === false ? "false" : "true"}">`);
  if (model.documentation) push(2, `<bpmn:documentation>${esc(model.documentation)}</bpmn:documentation>`);
  for (const el of model.elements) {
    const head = attrs({
      id: el.id, name: el.name,
      default: el.default && model.flows.some((f) => f.id === el.default && f.source === el.id) ? el.default : undefined,
      attachedToRef: el.type === "boundaryEvent" ? el.attachedTo : undefined,
      cancelActivity: el.type === "boundaryEvent" && el.interrupting === false ? "false" : undefined,
    });
    const body = [];
    if (el.documentation) body.push(`<bpmn:documentation>${esc(el.documentation)}</bpmn:documentation>`);
    const ext = extensions(el);
    if (ext.length) body.push(`<bpmn:extensionElements>`, ...ext.map((r) => "  " + r), `</bpmn:extensionElements>`);
    for (const f of incoming(model, el.id)) body.push(`<bpmn:incoming>${esc(f.id)}</bpmn:incoming>`);
    for (const f of outgoing(model, el.id)) body.push(`<bpmn:outgoing>${esc(f.id)}</bpmn:outgoing>`);
    if (family(el.type) === "event") body.push(...eventDefinition(el, messageIds));
    else body.push(...multiInstance(el));
    if (body.length) push(2, `<bpmn:${el.type}${head}>`, ...body.map((r) => "  " + r), `</bpmn:${el.type}>`);
    else push(2, `<bpmn:${el.type}${head} />`);
  }
  for (const f of model.flows) {
    const head = attrs({ id: f.id, name: f.name, sourceRef: f.source, targetRef: f.target });
    if (f.condition) {
      push(2, `<bpmn:sequenceFlow${head}>`, `  <bpmn:conditionExpression xsi:type="bpmn:tFormalExpression">${esc(f.condition)}</bpmn:conditionExpression>`, `</bpmn:sequenceFlow>`);
    } else {
      push(2, `<bpmn:sequenceFlow${head} />`);
    }
  }
  push(1, `</bpmn:process>`);
  push(1, `<bpmndi:BPMNDiagram id="BPMNDiagram_1">`);
  push(2, `<bpmndi:BPMNPlane id="BPMNPlane_1" bpmnElement="${esc(model.id)}">`);
  for (const el of model.elements) {
    push(3, `<bpmndi:BPMNShape${attrs({ id: `${el.id}_di`, bpmnElement: el.id, isMarkerVisible: el.type === "exclusiveGateway" ? "true" : undefined })}>`,
      `  <dc:Bounds x="${el.x}" y="${el.y}" width="${el.w}" height="${el.h}" />`, `</bpmndi:BPMNShape>`);
  }
  for (const f of model.flows) {
    push(3, `<bpmndi:BPMNEdge${attrs({ id: `${f.id}_di`, bpmnElement: f.id })}>`,
      ...(f.waypoints || []).map((p) => `  <di:waypoint x="${p.x}" y="${p.y}" />`), `</bpmndi:BPMNEdge>`);
  }
  push(2, `</bpmndi:BPMNPlane>`);
  push(1, `</bpmndi:BPMNDiagram>`);
  push(0, `</bpmn:definitions>`);
  return lines.join("\n") + "\n";
}

// --------------------------------------------------------------- import

const kids = (node, ns, local) => [...node.children].filter((c) => c.namespaceURI === ns && c.localName === local);
const kid = (node, ns, local) => kids(node, ns, local)[0] || null;

function extension(node, local) {
  const holder = kid(node, NS.bpmn, "extensionElements");
  return holder ? kids(holder, NS.zeebe, local) : [];
}

function readMappings(node, el) {
  const io = extension(node, "ioMapping")[0];
  el.inputs = io ? kids(io, NS.zeebe, "input").map((m) => ({ source: m.getAttribute("source") || "", target: m.getAttribute("target") || "" })) : [];
  el.outputs = io ? kids(io, NS.zeebe, "output").map((m) => ({ source: m.getAttribute("source") || "", target: m.getAttribute("target") || "" })) : [];
}

/** Reads a BPMN 2.0 document. Throws an Error with a readable message. */
export function fromXml(text) {
  const doc = new DOMParser().parseFromString(text, "application/xml");
  if (doc.getElementsByTagName("parsererror").length) throw new Error("The file is not valid XML.");
  const root = doc.documentElement;
  if (root.namespaceURI !== NS.bpmn || root.localName !== "definitions") throw new Error("The file is not BPMN 2.0.");
  const processes = kids(root, NS.bpmn, "process");
  const process = processes.find((p) => p.getAttribute("isExecutable") === "true") || processes[0];
  if (!process) throw new Error("The file contains no process.");

  const messages = new Map();
  for (const m of kids(root, NS.bpmn, "message")) {
    const sub = extension(m, "subscription")[0];
    messages.set(m.getAttribute("id"), { name: m.getAttribute("name") || "", correlationKey: sub ? sub.getAttribute("correlationKey") || "" : "" });
  }

  const model = { id: process.getAttribute("id") || "process", name: process.getAttribute("name") || "", executable: process.getAttribute("isExecutable") !== "false", elements: [], flows: [] };
  const doc0 = kid(process, NS.bpmn, "documentation");
  if (doc0) model.documentation = doc0.textContent;
  const known = [...EVENTS, ...GATEWAYS, ...ACTIVITIES];

  for (const node of process.children) {
    if (node.namespaceURI !== NS.bpmn) continue;
    const type = node.localName;
    if (type === "sequenceFlow") {
      const condition = kid(node, NS.bpmn, "conditionExpression");
      model.flows.push({ id: node.getAttribute("id"), name: node.getAttribute("name") || "", source: node.getAttribute("sourceRef"), target: node.getAttribute("targetRef"), condition: condition ? condition.textContent.trim() : "", waypoints: [] });
      continue;
    }
    if (!known.includes(type)) continue;
    const [w, h] = SIZE[family(type)];
    const el = { id: node.getAttribute("id"), type, name: node.getAttribute("name") || "", x: 0, y: 0, w, h };
    const documentation = kid(node, NS.bpmn, "documentation");
    if (documentation) el.documentation = documentation.textContent;
    readMappings(node, el);
    if (node.getAttribute("default")) el.default = node.getAttribute("default");

    const definition = [...node.children].find((c) => c.namespaceURI === NS.bpmn && c.localName.endsWith("EventDefinition"));
    const job = extension(node, "taskDefinition")[0];
    const jobType = job ? job.getAttribute("type") || "" : "";
    const headers = extension(node, "taskHeaders")[0];
    const headerList = headers ? kids(headers, NS.zeebe, "header").map((hd) => ({ key: hd.getAttribute("key") || "", value: hd.getAttribute("value") || "" })) : [];

    if (definition) {
      const what = definition.localName.replace("EventDefinition", "");
      if (what === "timer") {
        el.trigger = "timer";
        for (const [tag, kind] of [["timeDuration", "duration"], ["timeDate", "date"], ["timeCycle", "cycle"]]) {
          const value = kid(definition, NS.bpmn, tag);
          if (value) Object.assign(el, { timerKind: kind, timerValue: value.textContent.trim() });
        }
      } else if (what === "message") {
        const message = messages.get(definition.getAttribute("messageRef")) || { name: "", correlationKey: "" };
        if (jobType === JOB_RESULT) el.trigger = "reply";
        else if (type === "startEvent" && message.name.startsWith(CAPABILITY_PREFIX) && message.name.includes("/")) {
          const [quantity, ...rest] = message.name.slice(CAPABILITY_PREFIX.length).split("/");
          Object.assign(el, { trigger: "capability", quantity, method: rest.join("/") });
        } else Object.assign(el, { trigger: "message", messageName: message.name, correlationKey: message.correlationKey });
      } else el.trigger = what;
    }
    if (type === "boundaryEvent") {
      el.attachedTo = node.getAttribute("attachedToRef");
      el.interrupting = node.getAttribute("cancelActivity") !== "false";
    }
    const pick = (keys) => Object.fromEntries(headerList.filter((hd) => keys.includes(hd.key) && hd.value.trim()).map((hd) => [hd.key, hd.value]));
    if (jobType === JOB_REQUEST) {
      const header = (key) => (headerList.find((hd) => hd.key === key) || { value: "" }).value;
      Object.assign(el, { impl: "request", quantity: header("quantity"), methods: header("methods").split(",").map((m) => m.trim()).filter(Boolean), resultVariable: header("resultVariable"), terms: pick(TERM_KEYS) });
      el.headers = headerList.filter((hd) => !["quantity", "methods", "resultVariable", ...TERM_KEYS].includes(hd.key));
    } else if (jobType === JOB_SCHEDULE && family(type) !== "event") {
      Object.assign(el, { impl: "schedule", schedule: pick(SCHEDULE_KEYS) });
      el.headers = headerList.filter((hd) => !SCHEDULE_KEYS.includes(hd.key));
    } else if (jobType === JOB_RESULT) {
      if (family(type) !== "event") el.impl = "reply";
    } else if (jobType) {
      el.jobType = jobType;
      el.headers = headerList;
    }
    const form = extension(node, "formDefinition")[0];
    if (form) {
      if (form.getAttribute("formId")) el.formId = form.getAttribute("formId");
      else if (form.getAttribute("formKey")) el.formKey = form.getAttribute("formKey");
    }
    const assignment = extension(node, "assignmentDefinition")[0];
    if (assignment) for (const name of ["assignee", "candidateGroups", "candidateUsers"]) if (assignment.getAttribute(name)) el[name] = assignment.getAttribute(name);
    const schedule = extension(node, "taskSchedule")[0];
    if (schedule && schedule.getAttribute("dueDate")) el.dueDate = schedule.getAttribute("dueDate");
    const script = extension(node, "script")[0];
    if (script) Object.assign(el, { expression: script.getAttribute("expression") || "", resultVariable: script.getAttribute("resultVariable") || "" });
    const called = extension(node, "calledElement")[0];
    if (called) {
      el.processId = called.getAttribute("processId") || "";
      if (called.getAttribute("propagateAllChildVariables") === "false") el.propagateAllChildVariables = false;
      if (called.getAttribute("propagateAllParentVariables") === "false") el.propagateAllParentVariables = false;
    }
    const multi = kid(node, NS.bpmn, "multiInstanceLoopCharacteristics");
    if (multi) {
      const loop = extension(multi, "loopCharacteristics")[0];
      const completion = kid(multi, NS.bpmn, "completionCondition");
      el.multi = { sequential: multi.getAttribute("isSequential") === "true", completionCondition: completion ? completion.textContent.trim() : "" };
      for (const name of ["inputCollection", "inputElement", "outputCollection", "outputElement"]) el.multi[name] = loop ? loop.getAttribute(name) || "" : "";
    }
    model.elements.push(el);
  }

  // Positions from the diagram interchange part; a file without one gets
  // a simple left-to-right layout.
  let placed = 0;
  for (const shape of root.getElementsByTagNameNS(NS.bpmndi, "BPMNShape")) {
    const el = elementById(model, shape.getAttribute("bpmnElement"));
    const bounds = kid(shape, NS.dc, "Bounds");
    if (!el || !bounds) continue;
    Object.assign(el, { x: Math.round(Number(bounds.getAttribute("x"))), y: Math.round(Number(bounds.getAttribute("y"))), w: Math.round(Number(bounds.getAttribute("width"))), h: Math.round(Number(bounds.getAttribute("height"))) });
    placed += 1;
  }
  for (const edge of root.getElementsByTagNameNS(NS.bpmndi, "BPMNEdge")) {
    const flow = flowById(model, edge.getAttribute("bpmnElement"));
    if (flow) flow.waypoints = kids(edge, NS.di, "waypoint").map((p) => ({ x: Math.round(Number(p.getAttribute("x"))), y: Math.round(Number(p.getAttribute("y"))) }));
  }
  model.flows = model.flows.filter((f) => elementById(model, f.source) && elementById(model, f.target));
  if (placed < model.elements.length) autoLayout(model);
  for (const flow of model.flows) if (flow.waypoints.length < 2) reroute(model, flow);
  return model;
}

/** Places elements in columns by their distance from a start event. */
export function autoLayout(model) {
  const depth = new Map();
  const starts = model.elements.filter((e) => e.type !== "boundaryEvent" && !incoming(model, e.id).length);
  const queue = starts.map((e) => [e.id, 0]);
  while (queue.length) {
    const [id, d] = queue.shift();
    if (depth.has(id) && depth.get(id) >= d) continue;
    if (d > model.elements.length) continue;
    depth.set(id, d);
    for (const f of outgoing(model, id)) queue.push([f.target, d + 1]);
  }
  const columns = new Map();
  for (const el of model.elements) {
    if (el.type === "boundaryEvent") continue;
    const d = depth.get(el.id) || 0;
    const row = columns.get(d) || 0;
    columns.set(d, row + 1);
    el.x = 160 + d * 180 - el.w / 2;
    el.y = 140 + row * 130 - el.h / 2;
  }
  for (const el of model.elements) {
    if (el.type !== "boundaryEvent") continue;
    const host = elementById(model, el.attachedTo);
    if (host) Object.assign(el, { x: host.x + host.w - 40, y: host.y + host.h - 18 });
  }
  for (const flow of model.flows) reroute(model, flow);
}
