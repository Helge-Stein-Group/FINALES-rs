//! The executable process model, read from BPMN 2.0 XML.
//!
//! The file format is the one Camunda Modeler writes for Camunda 8: standard
//! BPMN with `zeebe:` extension elements for forms, assignments, variable
//! mappings and multi-instance settings. Two conventions tie a model to the
//! FINALES capability registry, both expressible in any BPMN editor:
//!
//! * A service task with job type `finales.request` and the task headers
//!   `quantity` and `methods` requests a capability. Its input mappings
//!   build the request parameters; the result data comes back as the local
//!   variable `result`.
//! * A message start event whose message is named
//!   `finales:<quantity>/<method>` makes the process a *provider* of that
//!   capability: a matching request starts an instance. An element with job
//!   type `finales.result` (typically a message end event) posts the result.

use finales_core::feel;
use finales_core::time::{Duration, Timestamp};
use finales_core::xml::{self, Element};
use std::collections::{BTreeSet, HashMap};
use std::fmt;

pub const NS_BPMN: &str = "http://www.omg.org/spec/BPMN/20100524/MODEL";
pub const NS_ZEEBE: &str = "http://camunda.org/schema/zeebe/1.0";

/// Job type of a service task that requests a capability.
pub const JOB_REQUEST: &str = "finales.request";
/// Job type of an element that posts the result of a provided capability.
pub const JOB_RESULT: &str = "finales.result";
/// Job type of a task that tells the requester what was booked and when
/// the result is expected.
pub const JOB_SCHEDULE: &str = "finales.schedule";
/// Task headers of a capability request that set its terms, with the name
/// each has in the request.
pub const TERM_HEADERS: [(&str, &str); 8] = [
    ("priority", "priority"),
    ("budget", "budget"),
    ("currency", "currency"),
    ("allocation", "allocation"),
    ("award", "award"),
    ("offersFor", "offers_for"),
    ("neededBy", "needed_by"),
    ("qos", "qos"),
];
/// Task headers of a schedule task, with the name each has in the schedule.
pub const SCHEDULE_HEADERS: [(&str, &str); 6] = [
    ("resource", "resource"),
    ("bookedFrom", "booked_from"),
    ("bookedUntil", "booked_until"),
    ("expectedAt", "expected_at"),
    ("bookingRef", "booking_ref"),
    ("note", "note"),
];
/// Prefix of the message name that marks a capability-providing start event.
pub const CAPABILITY_MESSAGE_PREFIX: &str = "finales:";

#[derive(Clone, Debug, PartialEq)]
pub struct Mapping {
    pub source: String,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Timer {
    /// ISO 8601 duration, e.g. `PT30M`, or an expression yielding one.
    Duration(String),
    /// ISO 8601 date-time, or an expression yielding one.
    Date(String),
    Cycle(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FormRef {
    /// A form stored on the server, referenced by its id.
    Linked(String),
    /// A form-js document embedded in the BPMN file.
    Embedded(String),
    /// A form key this engine does not interpret; kept for display.
    Key(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct MultiInstance {
    pub sequential: bool,
    pub input_collection: String,
    pub input_element: Option<String>,
    pub output_collection: Option<String>,
    pub output_element: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// Started through the API or the UI.
    StartEvent,
    /// Started by a request for the capability this process provides.
    CapabilityStart {
        quantity: String,
        method: String,
    },
    /// Started by publishing a message with this name.
    MessageStart {
        message: String,
    },
    EndEvent,
    TerminateEnd,
    /// Posts the result of the provided capability, then ends.
    ReplyEnd,
    /// A task without behaviour (plain or manual task, none throw event).
    Task,
    UserTask {
        form: Option<FormRef>,
        assignee: Option<String>,
        candidate_groups: Option<String>,
        candidate_users: Option<String>,
        due_date: Option<String>,
    },
    /// Requests a capability and waits for a tenant to post the result.
    CapabilityTask {
        quantity: String,
        methods: Vec<String>,
        result_variable: Option<String>,
        /// Priority, budget and how the request is allocated: pairs of
        /// request field and text or expression.
        terms: Vec<(String, String)>,
    },
    /// Posts the result of the provided capability and continues.
    ReplyTask,
    /// Records on the request being served what was booked and when the
    /// result is expected: pairs of schedule field and text or expression.
    ScheduleTask {
        fields: Vec<(String, String)>,
    },
    ScriptTask {
        expression: String,
        result_variable: String,
    },
    CallActivity {
        process_id: String,
        propagate_parent: bool,
        propagate_child: bool,
    },
    ExclusiveGateway,
    ParallelGateway,
    TimerCatch(Timer),
    MessageCatch {
        message: String,
        correlation_key: Option<String>,
    },
    BoundaryTimer {
        timer: Timer,
        interrupting: bool,
        attached_to: String,
    },
    /// Parsed but not executable; reported by [`ProcessModel::lint`].
    Unsupported(String),
}

impl Kind {
    /// Tasks and call activities: elements that can carry boundary events
    /// and multi-instance markers.
    pub fn is_activity(&self) -> bool {
        matches!(
            self,
            Kind::Task
                | Kind::UserTask { .. }
                | Kind::CapabilityTask { .. }
                | Kind::ReplyTask
                | Kind::ScheduleTask { .. }
                | Kind::ScriptTask { .. }
                | Kind::CallActivity { .. }
        )
    }

    pub fn is_start(&self) -> bool {
        matches!(self, Kind::StartEvent | Kind::CapabilityStart { .. } | Kind::MessageStart { .. })
    }

    /// A short machine-readable name, used in the API.
    pub fn label(&self) -> &'static str {
        match self {
            Kind::StartEvent => "startEvent",
            Kind::CapabilityStart { .. } => "capabilityStart",
            Kind::MessageStart { .. } => "messageStart",
            Kind::EndEvent => "endEvent",
            Kind::TerminateEnd => "terminateEnd",
            Kind::ReplyEnd => "replyEnd",
            Kind::Task => "task",
            Kind::UserTask { .. } => "userTask",
            Kind::CapabilityTask { .. } => "capabilityTask",
            Kind::ReplyTask => "replyTask",
            Kind::ScheduleTask { .. } => "scheduleTask",
            Kind::ScriptTask { .. } => "scriptTask",
            Kind::CallActivity { .. } => "callActivity",
            Kind::ExclusiveGateway => "exclusiveGateway",
            Kind::ParallelGateway => "parallelGateway",
            Kind::TimerCatch(_) => "timerCatch",
            Kind::MessageCatch { .. } => "messageCatch",
            Kind::BoundaryTimer { .. } => "boundaryTimer",
            Kind::Unsupported(_) => "unsupported",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: String,
    pub name: Option<String>,
    pub kind: Kind,
    pub incoming: Vec<String>,
    pub outgoing: Vec<String>,
    pub default_flow: Option<String>,
    pub inputs: Vec<Mapping>,
    pub outputs: Vec<Mapping>,
    pub multi: Option<MultiInstance>,
    /// The form shown when a person starts the process (start events only).
    pub start_form: Option<FormRef>,
}

impl Node {
    /// The name if there is one, otherwise the id.
    pub fn display_name(&self) -> &str {
        self.name.as_deref().filter(|n| !n.trim().is_empty()).unwrap_or(&self.id)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Flow {
    pub id: String,
    pub name: Option<String>,
    pub source: String,
    pub target: String,
    pub condition: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

/// A finding about a model. Errors block deployment.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub severity: Severity,
    pub element: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelError(pub String);

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ModelError {}

#[derive(Clone, Debug)]
pub struct ProcessModel {
    pub id: String,
    pub name: Option<String>,
    pub executable: bool,
    /// Flow nodes in document order.
    pub nodes: Vec<Node>,
    pub flows: Vec<Flow>,
    /// Other processes found in the same file; only the first executable
    /// process is deployed.
    pub ignored_processes: Vec<String>,
    node_index: HashMap<String, usize>,
    flow_index: HashMap<String, usize>,
}

fn zeebe<'a>(element: &'a Element, name: &'a str) -> Option<&'a Element> {
    element.child(NS_BPMN, "extensionElements").and_then(|ext| ext.child(NS_ZEEBE, name))
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
}

fn mappings(element: &Element, direction: &str) -> Vec<Mapping> {
    zeebe(element, "ioMapping")
        .map(|io| {
            io.children_named(NS_ZEEBE, direction)
                .map(|m| Mapping {
                    source: m.attr("source").unwrap_or_default().to_string(),
                    target: m.attr("target").unwrap_or_default().to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn headers(element: &Element) -> Vec<(String, String)> {
    zeebe(element, "taskHeaders")
        .map(|h| {
            h.children_named(NS_ZEEBE, "header")
                .map(|x| {
                    (x.attr("key").unwrap_or_default().to_string(), x.attr("value").unwrap_or_default().to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The headers among `known` that are set, under the names they map to.
fn named_headers(headers: &[(String, String)], known: &[(&str, &str)]) -> Vec<(String, String)> {
    known
        .iter()
        .filter_map(|(key, name)| header(headers, key).map(|value| (name.to_string(), value.trim().to_string())))
        .collect()
}

fn header<'a>(headers: &'a [(String, String)], key: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).filter(|v| !v.trim().is_empty())
}

fn timer_of(definition: &Element) -> Option<Timer> {
    for (name, make) in [
        ("timeDuration", Timer::Duration as fn(String) -> Timer),
        ("timeDate", Timer::Date as fn(String) -> Timer),
        ("timeCycle", Timer::Cycle as fn(String) -> Timer),
    ] {
        if let Some(child) = definition.child(NS_BPMN, name) {
            return Some(make(child.text()));
        }
    }
    None
}

/// Splits `finales:<quantity>/<method>` into its parts.
pub fn parse_capability_message(name: &str) -> Option<(String, String)> {
    let (quantity, method) = name.strip_prefix(CAPABILITY_MESSAGE_PREFIX)?.split_once('/')?;
    let (quantity, method) = (quantity.trim(), method.trim());
    (!quantity.is_empty() && !method.is_empty()).then(|| (quantity.to_string(), method.to_string()))
}

struct Reader<'a> {
    /// message id → (name, correlation key)
    messages: HashMap<&'a str, (String, Option<String>)>,
    /// embedded form id → form JSON
    embedded_forms: HashMap<&'a str, String>,
}

impl Reader<'_> {
    fn form(&self, element: &Element) -> Option<FormRef> {
        let definition = zeebe(element, "formDefinition")?;
        if let Some(id) = non_empty(definition.attr("formId")) {
            return Some(FormRef::Linked(id));
        }
        let key = non_empty(definition.attr("formKey")).or_else(|| non_empty(definition.attr("externalReference")))?;
        match key.strip_prefix("camunda-forms:bpmn:").and_then(|id| self.embedded_forms.get(id)) {
            Some(json) => Some(FormRef::Embedded(json.clone())),
            None => Some(FormRef::Key(key)),
        }
    }

    fn message(&self, definition: &Element) -> Option<(String, Option<String>)> {
        self.messages.get(definition.attr("messageRef")?).cloned()
    }

    /// The job type of a task-like element, looking on the element itself
    /// and inside a message event definition.
    fn job_type(&self, element: &Element) -> Option<String> {
        let direct = zeebe(element, "taskDefinition");
        let nested = element.child(NS_BPMN, "messageEventDefinition").and_then(|d| zeebe(d, "taskDefinition"));
        non_empty(direct.or(nested).and_then(|t| t.attr("type")))
    }

    fn job(&self, element: &Element, what: &str) -> Kind {
        let job_type = self.job_type(element);
        match job_type.as_deref() {
            Some(JOB_REQUEST) => {
                let headers = headers(element);
                let methods: Vec<String> = header(&headers, "methods")
                    .or_else(|| header(&headers, "method"))
                    .unwrap_or_default()
                    .split(',')
                    .map(|m| m.trim().to_string())
                    .filter(|m| !m.is_empty())
                    .collect();
                Kind::CapabilityTask {
                    quantity: header(&headers, "quantity").unwrap_or_default().trim().to_string(),
                    methods,
                    result_variable: header(&headers, "resultVariable").map(|v| v.trim().to_string()),
                    terms: named_headers(&headers, &TERM_HEADERS),
                }
            }
            Some(JOB_RESULT) => Kind::ReplyTask,
            Some(JOB_SCHEDULE) => Kind::ScheduleTask { fields: named_headers(&headers(element), &SCHEDULE_HEADERS) },
            Some(other) => Kind::Unsupported(format!(
                "{what} with job type \"{other}\"; use \"{JOB_REQUEST}\" with the headers quantity and methods"
            )),
            None => Kind::Unsupported(format!(
                "{what} without a capability; set the job type \"{JOB_REQUEST}\" and the headers quantity and methods"
            )),
        }
    }

    fn kind(&self, element: &Element) -> Option<Kind> {
        let event_definition = |name: &str| element.child(NS_BPMN, name);
        let other_definition = || {
            element
                .elements()
                .find(|e| e.namespace.as_deref() == Some(NS_BPMN) && e.local.ends_with("EventDefinition"))
                .map(|e| e.local.trim_end_matches("EventDefinition").to_string())
        };
        Some(match element.local.as_str() {
            "startEvent" => {
                if let Some(definition) = event_definition("messageEventDefinition") {
                    match self.message(definition) {
                        Some((name, _)) => match parse_capability_message(&name) {
                            Some((quantity, method)) => Kind::CapabilityStart { quantity, method },
                            None => Kind::MessageStart { message: name },
                        },
                        None => Kind::Unsupported("message start event without a message".into()),
                    }
                } else if let Some(other) = other_definition() {
                    Kind::Unsupported(format!("{other} start event"))
                } else {
                    Kind::StartEvent
                }
            }
            "endEvent" => {
                if event_definition("terminateEventDefinition").is_some() {
                    Kind::TerminateEnd
                } else if event_definition("messageEventDefinition").is_some() {
                    match self.job_type(element).as_deref() {
                        Some(JOB_RESULT) => Kind::ReplyEnd,
                        _ => Kind::Unsupported(format!(
                            "message end event; only the job type \"{JOB_RESULT}\" is supported"
                        )),
                    }
                } else if let Some(other) = other_definition() {
                    Kind::Unsupported(format!("{other} end event"))
                } else {
                    Kind::EndEvent
                }
            }
            "task" | "manualTask" => Kind::Task,
            "userTask" => {
                let assignment = zeebe(element, "assignmentDefinition");
                let schedule = zeebe(element, "taskSchedule");
                Kind::UserTask {
                    form: self.form(element),
                    assignee: non_empty(assignment.and_then(|a| a.attr("assignee"))),
                    candidate_groups: non_empty(assignment.and_then(|a| a.attr("candidateGroups"))),
                    candidate_users: non_empty(assignment.and_then(|a| a.attr("candidateUsers"))),
                    due_date: non_empty(schedule.and_then(|s| s.attr("dueDate"))),
                }
            }
            "serviceTask" => self.job(element, "service task"),
            "sendTask" => self.job(element, "send task"),
            "receiveTask" => match self.messages.get(element.attr("messageRef").unwrap_or_default()) {
                Some((message, correlation_key)) => {
                    Kind::MessageCatch { message: message.clone(), correlation_key: correlation_key.clone() }
                }
                None => Kind::Unsupported("receive task without a message".into()),
            },
            "scriptTask" => match zeebe(element, "script") {
                Some(script) => Kind::ScriptTask {
                    expression: script.attr("expression").unwrap_or_default().to_string(),
                    result_variable: script.attr("resultVariable").unwrap_or_default().trim().to_string(),
                },
                None => Kind::Unsupported("script task without a FEEL expression (zeebe:script)".into()),
            },
            "callActivity" => {
                let called = zeebe(element, "calledElement");
                let flag = |name: &str, default: bool| {
                    called.and_then(|c| c.attr(name)).map_or(default, |v| v.trim() == "true")
                };
                Kind::CallActivity {
                    process_id: called.and_then(|c| c.attr("processId")).unwrap_or_default().trim().to_string(),
                    propagate_parent: flag("propagateAllParentVariables", true),
                    propagate_child: flag("propagateAllChildVariables", true),
                }
            }
            "exclusiveGateway" => Kind::ExclusiveGateway,
            "parallelGateway" => Kind::ParallelGateway,
            "intermediateCatchEvent" => {
                if let Some(timer) = event_definition("timerEventDefinition").and_then(timer_of) {
                    Kind::TimerCatch(timer)
                } else if let Some(definition) = event_definition("messageEventDefinition") {
                    match self.message(definition) {
                        Some((message, correlation_key)) => Kind::MessageCatch { message, correlation_key },
                        None => Kind::Unsupported("message catch event without a message".into()),
                    }
                } else {
                    Kind::Unsupported(format!(
                        "{} intermediate catch event",
                        other_definition().unwrap_or_else(|| "untyped".into())
                    ))
                }
            }
            "intermediateThrowEvent" => {
                if event_definition("messageEventDefinition").is_some() {
                    match self.job_type(element).as_deref() {
                        Some(JOB_RESULT) => Kind::ReplyTask,
                        _ => Kind::Unsupported(format!(
                            "message throw event; only the job type \"{JOB_RESULT}\" is supported"
                        )),
                    }
                } else if let Some(other) = other_definition() {
                    Kind::Unsupported(format!("{other} throw event"))
                } else {
                    Kind::Task
                }
            }
            "boundaryEvent" => {
                let attached_to = element.attr("attachedToRef").unwrap_or_default().to_string();
                let interrupting = element.attr("cancelActivity").is_none_or(|v| v.trim() != "false");
                match event_definition("timerEventDefinition").and_then(timer_of) {
                    Some(timer) => Kind::BoundaryTimer { timer, interrupting, attached_to },
                    None => Kind::Unsupported(format!(
                        "{} boundary event; only timer boundary events are supported",
                        other_definition().unwrap_or_else(|| "untyped".into())
                    )),
                }
            }
            "subProcess" | "transaction" | "adHocSubProcess" => {
                Kind::Unsupported("embedded sub-process; use a call activity instead".into())
            }
            "inclusiveGateway" | "eventBasedGateway" | "complexGateway" => {
                Kind::Unsupported(element.local.replace("Gateway", " gateway"))
            }
            "businessRuleTask" => Kind::Unsupported("business rule task (DMN)".into()),
            _ => return None,
        })
    }

    fn multi_instance(&self, element: &Element) -> Option<MultiInstance> {
        let marker = element.child(NS_BPMN, "multiInstanceLoopCharacteristics")?;
        let settings = zeebe(marker, "loopCharacteristics");
        let attr = |name: &str| non_empty(settings.and_then(|s| s.attr(name)));
        Some(MultiInstance {
            sequential: marker.attr("isSequential").is_some_and(|v| v.trim() == "true"),
            input_collection: attr("inputCollection").unwrap_or_default(),
            input_element: attr("inputElement"),
            output_collection: attr("outputCollection"),
            output_element: attr("outputElement"),
        })
    }
}

/// Elements that may appear in a process without being flow nodes.
const NON_FLOW_ELEMENTS: [&str; 12] = [
    "extensionElements",
    "documentation",
    "laneSet",
    "textAnnotation",
    "association",
    "group",
    "dataObject",
    "dataObjectReference",
    "dataStoreReference",
    "ioSpecification",
    "property",
    "sequenceFlow",
];

impl ProcessModel {
    pub fn parse(text: &str) -> Result<ProcessModel, ModelError> {
        let root = xml::parse(text).map_err(|e| ModelError(e.to_string()))?;
        if !root.is(NS_BPMN, "definitions") {
            return Err(ModelError(format!(
                "this is not a BPMN 2.0 file: the root element is <{}>, expected <definitions> in the namespace {NS_BPMN}",
                root.local
            )));
        }
        let processes: Vec<&Element> = root.children_named(NS_BPMN, "process").collect();
        let process = processes
            .iter()
            .find(|p| p.attr("isExecutable") == Some("true"))
            .or(processes.first())
            .copied()
            .ok_or_else(|| ModelError("the file contains no process".into()))?;
        let id = non_empty(process.attr("id")).ok_or_else(|| ModelError("the process has no id".into()))?;
        let ignored_processes = processes
            .iter()
            .filter(|p| !std::ptr::eq(**p, process))
            .map(|p| p.attr("id").unwrap_or("(no id)").to_string())
            .collect();

        let mut reader = Reader { messages: HashMap::new(), embedded_forms: HashMap::new() };
        for message in root.children_named(NS_BPMN, "message") {
            if let Some(message_id) = message.attr("id") {
                let key = non_empty(zeebe(message, "subscription").and_then(|s| s.attr("correlationKey")));
                reader.messages.insert(message_id, (message.attr("name").unwrap_or_default().trim().to_string(), key));
            }
        }
        if let Some(extensions) = process.child(NS_BPMN, "extensionElements") {
            for form in extensions.children_named(NS_ZEEBE, "userTaskForm") {
                if let Some(form_id) = form.attr("id") {
                    reader.embedded_forms.insert(form_id, form.text());
                }
            }
        }

        let mut model = ProcessModel {
            id,
            name: non_empty(process.attr("name")),
            executable: process.attr("isExecutable") == Some("true"),
            nodes: Vec::new(),
            flows: Vec::new(),
            ignored_processes,
            node_index: HashMap::new(),
            flow_index: HashMap::new(),
        };

        for element in process.elements().filter(|e| e.namespace.as_deref() == Some(NS_BPMN)) {
            if element.local == "sequenceFlow" {
                let flow_id =
                    non_empty(element.attr("id")).ok_or_else(|| ModelError("a sequence flow has no id".into()))?;
                if model.flow_index.contains_key(&flow_id) || model.node_index.contains_key(&flow_id) {
                    return Err(ModelError(format!("the id {flow_id} is used more than once")));
                }
                model.flow_index.insert(flow_id.clone(), model.flows.len());
                model.flows.push(Flow {
                    id: flow_id,
                    name: non_empty(element.attr("name")),
                    source: element.attr("sourceRef").unwrap_or_default().to_string(),
                    target: element.attr("targetRef").unwrap_or_default().to_string(),
                    condition: non_empty(element.child(NS_BPMN, "conditionExpression").map(|c| c.text()).as_deref()),
                });
                continue;
            }
            let kind = match reader.kind(element) {
                Some(kind) => kind,
                None if NON_FLOW_ELEMENTS.contains(&element.local.as_str()) => continue,
                None => Kind::Unsupported(format!("<{}>", element.local)),
            };
            let node_id = non_empty(element.attr("id"))
                .ok_or_else(|| ModelError(format!("a <{}> element has no id", element.local)))?;
            if model.node_index.contains_key(&node_id) || model.flow_index.contains_key(&node_id) {
                return Err(ModelError(format!("the id {node_id} is used more than once")));
            }
            model.node_index.insert(node_id.clone(), model.nodes.len());
            model.nodes.push(Node {
                id: node_id,
                name: non_empty(element.attr("name")),
                start_form: if kind.is_start() { reader.form(element) } else { None },
                kind,
                incoming: Vec::new(),
                outgoing: Vec::new(),
                default_flow: non_empty(element.attr("default")),
                inputs: mappings(element, "input"),
                outputs: mappings(element, "output"),
                multi: reader.multi_instance(element),
            });
        }

        for flow in &model.flows {
            if let Some(&i) = model.node_index.get(&flow.source) {
                model.nodes[i].outgoing.push(flow.id.clone());
            }
            if let Some(&i) = model.node_index.get(&flow.target) {
                model.nodes[i].incoming.push(flow.id.clone());
            }
        }
        Ok(model)
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        self.node_index.get(id).map(|&i| &self.nodes[i])
    }

    pub fn flow(&self, id: &str) -> Option<&Flow> {
        self.flow_index.get(id).map(|&i| &self.flows[i])
    }

    /// Boundary events attached to the activity `id`.
    pub fn boundaries_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Node> {
        self.nodes
            .iter()
            .filter(move |n| matches!(&n.kind, Kind::BoundaryTimer { attached_to, .. } if attached_to == id))
    }

    /// The start event used when a person or the API starts the process.
    pub fn manual_start(&self) -> Option<&Node> {
        self.nodes.iter().find(|n| n.kind == Kind::StartEvent)
    }

    /// The capability this process provides, with the start event for it.
    pub fn capability_start(&self) -> Option<(&Node, &str, &str)> {
        self.nodes.iter().find_map(|n| match &n.kind {
            Kind::CapabilityStart { quantity, method } => Some((n, quantity.as_str(), method.as_str())),
            _ => None,
        })
    }

    pub fn message_start(&self, name: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| matches!(&n.kind, Kind::MessageStart { message } if message == name))
    }

    /// Every capability requested by a task of this process.
    pub fn requested_capabilities(&self) -> Vec<(&Node, &str, &[String])> {
        self.nodes
            .iter()
            .filter_map(|n| match &n.kind {
                Kind::CapabilityTask { quantity, methods, .. } => Some((n, quantity.as_str(), methods.as_slice())),
                _ => None,
            })
            .collect()
    }

    /// Checks the model for everything that would make it fail or surprise
    /// at run time. Errors must be fixed before deployment.
    pub fn lint(&self) -> Vec<Problem> {
        let mut out = Linter { model: self, problems: Vec::new() };
        out.run();
        out.problems
    }
}

struct Linter<'a> {
    model: &'a ProcessModel,
    problems: Vec<Problem>,
}

fn valid_target(target: &str) -> bool {
    !target.is_empty()
        && target.split('.').all(|part| {
            let mut chars = part.chars();
            chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
                && chars.all(|c| c.is_alphanumeric() || c == '_')
        })
}

impl Linter<'_> {
    fn error(&mut self, element: &str, message: impl Into<String>) {
        self.problems.push(Problem {
            severity: Severity::Error,
            element: Some(element.to_string()),
            message: message.into(),
        });
    }

    fn warn(&mut self, element: &str, message: impl Into<String>) {
        self.problems.push(Problem {
            severity: Severity::Warning,
            element: Some(element.to_string()),
            message: message.into(),
        });
    }

    fn expression(&mut self, element: &str, what: &str, value: &str) {
        if let Err(e) = feel::check_attribute(value) {
            self.error(element, format!("{what}: {e}"));
        }
    }

    /// For fields that only make sense as expressions.
    fn required_expression(&mut self, element: &str, what: &str, value: &str) {
        if value.trim().is_empty() {
            self.error(element, format!("{what} is missing"));
        } else if feel::expression_of(value).is_none() {
            self.error(element, format!("{what} must be an expression starting with \"=\""));
        } else {
            self.expression(element, what, value);
        }
    }

    fn timer(&mut self, element: &str, timer: &Timer) {
        match timer {
            Timer::Cycle(_) => self.error(element, "repeating timers (timeCycle) are not supported"),
            Timer::Duration(value) | Timer::Date(value) => {
                if value.trim().is_empty() {
                    self.error(element, "the timer has no value");
                } else if feel::expression_of(value).is_some() {
                    self.expression(element, "timer", value);
                } else if matches!(timer, Timer::Duration(_)) && Duration::parse(value).is_none() {
                    self.error(element, format!("\"{value}\" is not an ISO 8601 duration such as PT30M or P2D"));
                } else if matches!(timer, Timer::Date(_)) && Timestamp::parse(value).is_none() {
                    self.error(
                        element,
                        format!("\"{value}\" is not an ISO 8601 date-time such as 2026-12-01T09:00:00Z"),
                    );
                }
            }
        }
    }

    fn run(&mut self) {
        let model = self.model;
        if !model.executable {
            self.problems.push(Problem {
                severity: Severity::Warning,
                element: None,
                message: "the process is not marked as executable; it is deployed anyway".into(),
            });
        }
        for other in &model.ignored_processes {
            self.problems.push(Problem {
                severity: Severity::Warning,
                element: None,
                message: format!("the file contains another process ({other}) that is not deployed"),
            });
        }
        if !model.nodes.iter().any(|n| n.kind.is_start()) {
            self.problems.push(Problem {
                severity: Severity::Error,
                element: None,
                message: "the process has no start event".into(),
            });
        }
        if model.nodes.iter().filter(|n| n.kind == Kind::StartEvent).count() > 1 {
            self.problems.push(Problem {
                severity: Severity::Error,
                element: None,
                message: "the process has more than one plain start event".into(),
            });
        }
        if model.nodes.iter().filter(|n| matches!(n.kind, Kind::CapabilityStart { .. })).count() > 1 {
            self.problems.push(Problem {
                severity: Severity::Error,
                element: None,
                message: "a process can provide only one capability".into(),
            });
        }

        for flow in &model.flows {
            for (end, what) in [(&flow.source, "source"), (&flow.target, "target")] {
                if model.node(end).is_none() {
                    self.error(&flow.id, format!("the {what} of this flow ({end}) does not exist"));
                }
            }
            if let Some(condition) = &flow.condition {
                let source = feel::expression_of(condition).unwrap_or(condition);
                if let Err(e) = feel::parse(source) {
                    self.error(&flow.id, format!("condition: {e}"));
                }
            }
        }

        for node in &model.nodes {
            let id = node.id.as_str();
            for mapping in node.inputs.iter().chain(&node.outputs) {
                if !valid_target(&mapping.target) {
                    self.error(id, format!("\"{}\" is not a valid variable name for a mapping target", mapping.target));
                }
                self.expression(id, &format!("mapping to {}", mapping.target), &mapping.source);
            }
            if let Some(default) = &node.default_flow {
                if !node.outgoing.contains(default) {
                    self.error(id, format!("the default flow {default} does not leave this element"));
                }
            }

            match &node.kind {
                Kind::Unsupported(what) => self.error(id, format!("not supported: {what}")),
                Kind::StartEvent | Kind::CapabilityStart { .. } | Kind::MessageStart { .. } => {
                    if !node.incoming.is_empty() {
                        self.error(id, "a start event cannot have incoming flows");
                    }
                    if node.outgoing.is_empty() {
                        self.warn(id, "nothing follows this start event");
                    }
                }
                Kind::EndEvent | Kind::TerminateEnd | Kind::ReplyEnd => {
                    if !node.outgoing.is_empty() {
                        self.error(id, "an end event cannot have outgoing flows");
                    }
                }
                Kind::UserTask { assignee, candidate_groups, candidate_users, due_date, .. } => {
                    for (what, value) in [
                        ("assignee", assignee),
                        ("candidate groups", candidate_groups),
                        ("candidate users", candidate_users),
                        ("due date", due_date),
                    ] {
                        if let Some(value) = value {
                            self.expression(id, what, value);
                        }
                    }
                }
                Kind::CapabilityTask { quantity, methods, result_variable, terms } => {
                    if quantity.is_empty() {
                        self.error(id, "the task header \"quantity\" is missing");
                    }
                    if methods.is_empty() {
                        self.error(id, "the task header \"methods\" is missing");
                    }
                    for (name, value) in terms {
                        self.expression(id, &format!("the request's {}", name.replace('_', " ")), value);
                        if feel::expression_of(value).is_some() {
                            continue;
                        }
                        let allowed: &[&str] = match name.as_str() {
                            "priority" => &["low", "normal", "high", "urgent"],
                            "allocation" => &["first", "offers"],
                            "award" => &["manual", "cheapest", "earliest"],
                            _ => &[],
                        };
                        if !allowed.is_empty() && !allowed.contains(&value.to_ascii_lowercase().as_str()) {
                            self.error(
                                id,
                                format!("the request's {name} is \"{value}\"; use one of {}", allowed.join(", ")),
                            );
                        }
                        if name == "budget" && value.parse::<f64>().map_or(true, |b| !b.is_finite() || b < 0.0) {
                            self.error(
                                id,
                                format!("the request's budget is \"{value}\"; give a number that is not negative"),
                            );
                        }
                        if name == "offers_for" && Duration::parse(value).is_none() {
                            self.error(id, format!("\"{value}\" is not a duration; write it as in PT10M"));
                        }
                    }
                    if let Some(variable) = result_variable {
                        if !valid_target(variable) {
                            self.error(id, format!("\"{variable}\" is not a valid result variable name"));
                        }
                    }
                }
                Kind::ScriptTask { expression, result_variable } => {
                    self.required_expression(id, "the script expression", expression);
                    if !valid_target(result_variable) {
                        self.error(id, "the script task needs a result variable");
                    }
                }
                Kind::CallActivity { process_id, .. } => {
                    if process_id.is_empty() {
                        self.error(id, "the called process id is missing");
                    } else {
                        self.expression(id, "called process id", process_id);
                    }
                }
                Kind::ExclusiveGateway => {
                    if node.outgoing.len() > 1 {
                        for flow_id in &node.outgoing {
                            let unconditional = model.flow(flow_id).is_some_and(|f| f.condition.is_none());
                            if unconditional && node.default_flow.as_ref() != Some(flow_id) {
                                self.warn(flow_id, "this flow has no condition, so flows after it are never taken");
                            }
                        }
                        if node.default_flow.is_none() {
                            self.warn(
                                id,
                                "without a default flow, the process stops with an incident when no condition holds",
                            );
                        }
                    }
                }
                Kind::ParallelGateway => {
                    for flow_id in &node.outgoing {
                        if model.flow(flow_id).is_some_and(|f| f.condition.is_some()) {
                            self.warn(flow_id, "conditions on flows leaving a parallel gateway are ignored");
                        }
                    }
                }
                Kind::TimerCatch(timer) => self.timer(id, timer),
                Kind::MessageCatch { message, correlation_key } => {
                    if message.is_empty() {
                        self.error(id, "the message has no name");
                    }
                    if let Some(key) = correlation_key {
                        self.expression(id, "correlation key", key);
                    }
                }
                Kind::BoundaryTimer { timer, attached_to, .. } => {
                    self.timer(id, timer);
                    match model.node(attached_to) {
                        Some(host) if host.kind.is_activity() => {
                            if host.multi.is_some() {
                                self.error(id, "boundary events on multi-instance activities are not supported");
                            }
                            if matches!(
                                host.kind,
                                Kind::Task | Kind::ScriptTask { .. } | Kind::ReplyTask | Kind::ScheduleTask { .. }
                            ) {
                                self.warn(id, "the activity this is attached to never waits, so the timer cannot fire");
                            }
                        }
                        Some(_) => self.error(id, "boundary events can only be attached to tasks and call activities"),
                        None => {
                            self.error(id, format!("the element this is attached to ({attached_to}) does not exist"))
                        }
                    }
                    if !node.incoming.is_empty() {
                        self.error(id, "a boundary event cannot have incoming flows");
                    }
                    if node.outgoing.is_empty() {
                        self.warn(id, "nothing follows this boundary event");
                    }
                }
                Kind::ScheduleTask { fields } => {
                    for (name, value) in fields {
                        self.expression(id, &format!("the schedule's {}", name.replace('_', " ")), value);
                    }
                    if fields.is_empty() {
                        self.warn(id, "nothing is recorded here; set what was booked or when the result is expected");
                    }
                    if model.capability_start().is_none() {
                        self.error(
                            id,
                            "this step tells a requester when to expect the result, but the process is not started by a request",
                        );
                    }
                }
                Kind::Task | Kind::ReplyTask => {}
            }

            if let Some(multi) = &node.multi {
                if !node.kind.is_activity() {
                    self.error(id, "only tasks and call activities can be multi-instance");
                }
                self.required_expression(id, "the multi-instance input collection", &multi.input_collection);
                if let Some(element) = &multi.input_element {
                    if !valid_target(element) || element.contains('.') {
                        self.error(id, format!("\"{element}\" is not a valid input element name"));
                    }
                }
                if let Some(collection) = &multi.output_collection {
                    if !valid_target(collection) {
                        self.error(id, format!("\"{collection}\" is not a valid output collection name"));
                    }
                }
                if let Some(element) = &multi.output_element {
                    self.required_expression(id, "the multi-instance output element", element);
                }
            }
        }

        let provides = model.capability_start().is_some();
        let replies: Vec<&Node> =
            model.nodes.iter().filter(|n| matches!(n.kind, Kind::ReplyEnd | Kind::ReplyTask)).collect();
        if provides && replies.is_empty() {
            self.problems.push(Problem {
                severity: Severity::Warning,
                element: None,
                message: format!(
                    "the process provides a capability but never posts a result; add an element with the job type \"{JOB_RESULT}\""
                ),
            });
        }
        if !provides {
            for node in replies {
                self.error(
                    &node.id,
                    "this element posts a result, but the process is not started by a capability request",
                );
            }
        }

        self.reachability();
    }

    fn reachability(&mut self) {
        let model = self.model;
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut queue: Vec<&str> = model.nodes.iter().filter(|n| n.kind.is_start()).map(|n| n.id.as_str()).collect();
        while let Some(id) = queue.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(node) = model.node(id) else { continue };
            for flow_id in &node.outgoing {
                if let Some(flow) = model.flow(flow_id) {
                    queue.push(flow.target.as_str());
                }
            }
            queue.extend(model.boundaries_of(id).map(|b| b.id.as_str()));
        }
        for node in &model.nodes {
            if !seen.contains(node.id.as_str()) && !matches!(node.kind, Kind::Unsupported(_)) {
                self.warn(&node.id, "this element cannot be reached from a start event");
            }
        }
    }
}
