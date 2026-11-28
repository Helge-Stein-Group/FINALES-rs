//! Shared test support: a BPMN wrapper and a recording host.
#![allow(dead_code)]

use finales_bpmn::engine::{AuditEvent, ElementCtx, Host, Instance, InstanceState, UserTaskSpec};
use finales_bpmn::ProcessModel;
use finales_core::{Json, Map, Timestamp};

/// Wraps process content in a BPMN definitions element. `prolog` holds
/// root-level declarations such as messages.
pub fn bpmn_with(prolog: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL"
                  xmlns:zeebe="http://camunda.org/schema/zeebe/1.0"
                  xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" id="Definitions_1">
  {prolog}
  <bpmn:process id="p" name="Test process" isExecutable="true">
    {body}
  </bpmn:process>
</bpmn:definitions>"#
    )
}

pub fn bpmn(body: &str) -> String {
    bpmn_with("", body)
}

pub fn model(body: &str) -> ProcessModel {
    ProcessModel::parse(&bpmn(body)).expect("test model parses")
}

/// `<bpmn:sequenceFlow>` shorthand; an empty condition means none.
pub fn flow(id: &str, from: &str, to: &str, condition: &str) -> String {
    if condition.is_empty() {
        format!(r#"<bpmn:sequenceFlow id="{id}" sourceRef="{from}" targetRef="{to}"/>"#)
    } else {
        let escaped = condition.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        format!(
            r#"<bpmn:sequenceFlow id="{id}" sourceRef="{from}" targetRef="{to}"><bpmn:conditionExpression xsi:type="bpmn:tFormalExpression">{escaped}</bpmn:conditionExpression></bpmn:sequenceFlow>"#
        )
    }
}

pub fn vars(json: &str) -> Map {
    match Json::parse(json).expect("test variables parse") {
        Json::Obj(map) => map,
        other => panic!("expected an object, got {other}"),
    }
}

pub fn instance(variables: &str) -> Instance {
    Instance {
        key: "inst-1".into(),
        definition_key: "def-1".into(),
        process_id: "p".into(),
        version: 1,
        state: InstanceState::Active,
        variables: vars(variables),
        tokens: Vec::new(),
        next_token: 1,
        joins: Default::default(),
        parent: None,
        trigger_request: None,
        replied: false,
        business_key: None,
        started_by: Some("tester".into()),
        started_at: Timestamp(0).to_rfc3339(),
        ended_at: None,
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub id: String,
    pub element: String,
    pub token: u64,
    pub quantity: String,
    pub methods: Vec<String>,
    pub parameters: Json,
    pub terms: Json,
}

#[derive(Clone, Debug)]
pub struct Task {
    pub id: String,
    pub element: String,
    pub token: u64,
    pub spec: UserTaskSpec,
}

/// A host that records what the engine asks for.
#[derive(Default)]
pub struct MockHost {
    pub now: i64,
    pub counter: u32,
    pub requests: Vec<Request>,
    pub tasks: Vec<Task>,
    pub children: Vec<(String, String, Map, u64)>,
    pub results: Vec<(String, Json)>,
    pub schedules: Vec<(String, Json)>,
    pub canceled: Vec<String>,
    pub open_incidents: Vec<(String, String, String)>,
    pub closed_incidents: Vec<String>,
    pub audit: Vec<AuditEvent>,
    /// When set, the next request or result is rejected with this message.
    pub reject: Option<String>,
}

impl MockHost {
    fn next(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}-{}", self.counter)
    }

    /// The elements that were activated, in order.
    pub fn activated(&self) -> Vec<&str> {
        self.audit.iter().filter(|e| e.kind == "activated").filter_map(|e| e.element.as_deref()).collect()
    }

    pub fn flows(&self) -> Vec<&str> {
        self.audit.iter().filter(|e| e.kind == "flow").filter_map(|e| e.element.as_deref()).collect()
    }

    pub fn kinds(&self) -> Vec<&str> {
        self.audit.iter().map(|e| e.kind).collect()
    }
}

impl Host for MockHost {
    fn now(&self) -> Timestamp {
        Timestamp::from_secs(self.now)
    }

    fn create_request(
        &mut self,
        ctx: &ElementCtx,
        quantity: &str,
        methods: &[String],
        parameters: &Json,
        terms: &Json,
    ) -> Result<String, String> {
        if let Some(message) = self.reject.take() {
            return Err(message);
        }
        let id = self.next("req");
        self.requests.push(Request {
            id: id.clone(),
            element: ctx.element.to_string(),
            token: ctx.token,
            quantity: quantity.to_string(),
            methods: methods.to_vec(),
            parameters: parameters.clone(),
            terms: terms.clone(),
        });
        Ok(id)
    }

    fn update_schedule(&mut self, _: &ElementCtx, request: &str, schedule: &Json) -> Result<(), String> {
        if let Some(message) = self.reject.take() {
            return Err(message);
        }
        self.schedules.push((request.to_string(), schedule.clone()));
        Ok(())
    }

    fn post_result(&mut self, _: &ElementCtx, request: &str, data: &Json) -> Result<(), String> {
        if let Some(message) = self.reject.take() {
            return Err(message);
        }
        self.results.push((request.to_string(), data.clone()));
        Ok(())
    }

    fn create_user_task(&mut self, ctx: &ElementCtx, spec: UserTaskSpec) -> Result<String, String> {
        let id = self.next("task");
        self.tasks.push(Task { id: id.clone(), element: ctx.element.to_string(), token: ctx.token, spec });
        Ok(id)
    }

    fn start_child(&mut self, ctx: &ElementCtx, process_id: &str, variables: Map) -> Result<String, String> {
        if process_id == "missing" {
            return Err("no such process".into());
        }
        let id = self.next("child");
        self.children.push((id.clone(), process_id.to_string(), variables, ctx.token));
        Ok(id)
    }

    fn cancel_request(&mut self, request: &str, _: &str) {
        self.canceled.push(request.to_string());
    }

    fn cancel_user_task(&mut self, task: &str) {
        self.canceled.push(task.to_string());
    }

    fn cancel_child(&mut self, instance: &str, _: &str) {
        self.canceled.push(instance.to_string());
    }

    fn open_incident(&mut self, ctx: &ElementCtx, message: &str) -> String {
        let id = self.next("incident");
        self.open_incidents.push((id.clone(), ctx.element.to_string(), message.to_string()));
        id
    }

    fn close_incident(&mut self, incident: &str) {
        self.closed_incidents.push(incident.to_string());
    }

    fn audit(&mut self, _: &str, event: AuditEvent) {
        self.audit.push(event);
    }
}
